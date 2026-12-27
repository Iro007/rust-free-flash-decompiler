use crate::{RffdError, SwfIndex, index::inflate_exact};
use image::{ExtendedColorType, ImageEncoder, ImageReader, Limits, codecs::png::PngEncoder};
use std::{borrow::Cow, collections::HashMap, io::Cursor};
use swf::{BitmapFormat, DefineBitsLossless, Tag};

pub const MAX_BITMAP_PIXELS: usize = 16 * 1024 * 1024;

pub(crate) fn is_bitmap(code: u16) -> bool {
    matches!(code, 6 | 20 | 21 | 35 | 36 | 90)
}

/// A standalone image. JPEG2 and other self-contained images borrow the SWF.
pub struct Bitmap<'a> {
    pub id: u16,
    pub data: Cow<'a, [u8]>,
}

impl Bitmap<'_> {
    pub fn extension(&self) -> &'static str {
        match self.data.as_ref() {
            bytes if bytes.starts_with(b"\x89PNG\r\n\x1a\n") => "png",
            bytes if bytes.starts_with(b"GIF8") => "gif",
            _ => "jpg",
        }
    }

    pub fn dimensions(&self) -> Result<(u32, u32), RffdError> {
        let dimensions = reader(&self.data)?.into_dimensions().map_err(image_error)?;
        pixel_count(dimensions.0, dimensions.1)?;
        Ok(dimensions)
    }

    pub fn rgba(&self) -> Result<image::RgbaImage, RffdError> {
        self.dimensions()?;
        Ok(reader(&self.data)?
            .decode()
            .map_err(image_error)?
            .into_rgba8())
    }
}

/// Maps character IDs to tag indices; no bitmap is decoded to build this map.
pub struct BitmapLibrary<'a> {
    movie: &'a SwfIndex,
    edits: Option<&'a crate::SwfEditor>,
    tables: Option<&'a [u8]>,
    ids: HashMap<u16, usize>,
}

impl<'a> BitmapLibrary<'a> {
    pub fn new(movie: &'a SwfIndex) -> Self {
        let mut ids = HashMap::new();
        let mut tables = None;
        for tag in movie.tags() {
            if tag.code == 8 {
                tables = movie.raw_tag_payload(tag.index);
            } else if is_bitmap(tag.code)
                && let Some(bytes) = movie
                    .raw_tag_payload(tag.index)
                    .and_then(<[u8]>::first_chunk::<2>)
            {
                ids.insert(u16::from_le_bytes(*bytes), tag.index);
            }
        }
        Self {
            movie,
            edits: None,
            tables,
            ids,
        }
    }

    /// Replacements keep the original IDs, including bitmap fills in shapes.
    pub fn for_editor(edits: &'a crate::SwfEditor) -> Self {
        Self {
            edits: Some(edits),
            ..Self::new(edits.movie())
        }
    }

    pub fn contains(&self, id: u16) -> bool {
        self.ids.contains_key(&id)
    }

    pub fn get(&self, id: u16) -> Result<Bitmap<'a>, RffdError> {
        let tag = self
            .ids
            .get(&id)
            .ok_or_else(|| RffdError::ImageEncode(format!("no bitmap for character {id}")))?;
        self.at_tag(*tag)
    }

    pub fn at_tag(&self, tag_index: usize) -> Result<Bitmap<'a>, RffdError> {
        let tag = match self.edits {
            Some(edits) => edits.decode_tag(tag_index)?,
            None => self.movie.decode_tag(tag_index)?,
        };
        let (id, data) = match tag {
            Tag::DefineBits { id, jpeg_data } => {
                let data = clean_jpeg(jpeg_data);
                let bytes = match self.tables {
                    Some(t) if t.len() >= 4 => {
                        let prefix = t.strip_suffix(&[0xff, 0xd9]).unwrap_or(t);
                        let suffix = data.strip_prefix(&[0xff, 0xd8]).unwrap_or(data);
                        Cow::Owned([prefix, suffix].concat())
                    }
                    _ => Cow::Borrowed(data),
                };
                (id, bytes)
            }
            Tag::DefineBitsJpeg2 { id, jpeg_data } => (id, Cow::Borrowed(clean_jpeg(jpeg_data))),
            Tag::DefineBitsJpeg3(jpeg) => {
                let mut image = clean_jpeg(jpeg.data);
                let mut alpha = jpeg.alpha_data;
                // Some JPEG4 writers include the two deblocking bytes in AlphaDataOffset.
                if jpeg.version == 4
                    && image.len() >= 4
                    && image[image.len() - 4..].starts_with(&[0xff, 0xd9])
                {
                    let offset = image.len() - 2;
                    image = &image[..offset];
                    let full = self
                        .movie
                        .raw_tag_payload(tag_index)
                        .ok_or(RffdError::Truncated { offset })?;
                    alpha = &full[full.len() - alpha.len() - 2..];
                }
                if alpha.is_empty() {
                    (jpeg.id, Cow::Borrowed(image))
                } else {
                    let mut rgba = Bitmap {
                        id: jpeg.id,
                        data: Cow::Borrowed(image),
                    }
                    .rgba()?;
                    let (mask, _) = inflate_exact(alpha, rgba.len() / 4)?;
                    for (p, a) in rgba.pixels_mut().zip(mask) {
                        p[3] = a;
                    }
                    (
                        jpeg.id,
                        Cow::Owned(png(rgba.width(), rgba.height(), &rgba)?),
                    )
                }
            }
            Tag::DefineBitsLossless(bmp) => (bmp.id, Cow::Owned(lossless_to_png(&bmp)?)),
            _ => return Err(RffdError::ImageEncode("not a bitmap tag".into())),
        };
        Ok(Bitmap { id, data })
    }
}

fn clean_jpeg(data: &[u8]) -> &[u8] {
    if let Some(rest) = data.strip_prefix(&[0xff, 0xd9, 0xff, 0xd8]) {
        if rest.starts_with(&[0xff, 0xd8]) {
            rest
        } else {
            &data[2..]
        }
    } else {
        data
    }
}

fn reader(bytes: &[u8]) -> Result<ImageReader<Cursor<&[u8]>>, RffdError> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(65_535);
    limits.max_image_height = Some(65_535);
    limits.max_alloc = Some(128 << 20);
    reader.limits(limits);
    Ok(reader)
}

fn image_error(e: image::ImageError) -> RffdError {
    RffdError::ImageEncode(e.to_string())
}

fn pixel_count(w: u32, h: u32) -> Result<usize, RffdError> {
    let count = u64::from(w) * u64::from(h);
    if count == 0 || count > MAX_BITMAP_PIXELS as u64 {
        return Err(RffdError::ImageEncode(format!("unsupported size {w}x{h}")));
    }
    Ok(count as usize)
}

fn png(w: u32, h: u32, data: &[u8]) -> Result<Vec<u8>, RffdError> {
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes)
        .write_image(data, w, h, ExtendedColorType::Rgba8)
        .map_err(image_error)?;
    Ok(bytes)
}

fn straight(channel: u8, alpha: u8) -> u8 {
    if alpha == 0 || alpha == 255 {
        return channel;
    }
    ((u16::from(channel) * 255 + u16::from(alpha) / 2) / u16::from(alpha)).min(255) as u8
}

fn lossless_to_png(bmp: &DefineBitsLossless<'_>) -> Result<Vec<u8>, RffdError> {
    let (w, h) = (usize::from(bmp.width), usize::from(bmp.height));
    let count = pixel_count(w as u32, h as u32)?;
    let alpha = bmp.version == 2;
    let channels = if alpha { 4 } else { 3 };
    let (palette, stride) = match bmp.format {
        BitmapFormat::ColorMap8 { num_colors } => (
            (usize::from(num_colors) + 1) * channels,
            w.next_multiple_of(4),
        ),
        BitmapFormat::Rgb15 => (0, (2 * w).next_multiple_of(4)),
        BitmapFormat::Rgb32 => (0, w * 4),
    };
    let (mut raw, _) = inflate_exact(&bmp.data, palette + stride * h)?;
    let rgba = if bmp.format == BitmapFormat::Rgb32 {
        for p in raw.as_chunks_mut::<4>().0 {
            let a = if alpha { p[0] } else { 255 };
            *p = [straight(p[1], a), straight(p[2], a), straight(p[3], a), a];
        }
        raw
    } else {
        let mut out = Vec::with_capacity(count * 4);
        for row in raw[palette..].chunks_exact(stride) {
            if palette > 0 {
                for &idx in &row[..w] {
                    let base = usize::from(idx) * channels;
                    let p = raw[..palette].get(base..base + channels).ok_or_else(|| {
                        RffdError::ImageEncode("palette index out of range".into())
                    })?;
                    let a = if alpha { p[3] } else { 255 };
                    out.extend_from_slice(&[
                        straight(p[0], a),
                        straight(p[1], a),
                        straight(p[2], a),
                        a,
                    ]);
                }
            } else {
                for p in row[..w * 2].as_chunks::<2>().0 {
                    let rgb = u16::from_be_bytes(*p);
                    let expand = |v: u16| ((v & 31) * 255 / 31) as u8;
                    out.extend_from_slice(&[expand(rgb >> 10), expand(rgb >> 5), expand(rgb), 255]);
                }
            }
        }
        out
    };
    png(w as u32, h as u32, &rgba)
}
