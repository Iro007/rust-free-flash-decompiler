use crate::avm1::disassemble_avm1;
use crate::avm2::disassemble_abc;
use crate::error::RffdError;
use crate::index::SwfIndex;
use crate::svg::shape_to_svg;
use flate2::read::ZlibDecoder;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Read;
use std::path::Path;
use swf::{AudioCompression, BitmapFormat, DefineBitsLossless, Tag};

/// Filter specifying which asset categories to extract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssetFilter {
    pub images: bool,
    pub shapes: bool,
    pub sounds: bool,
    pub fonts: bool,
    pub binary: bool,
    pub scripts: bool,
}

impl AssetFilter {
    pub const fn all() -> Self {
        Self {
            images: true,
            shapes: true,
            sounds: true,
            fonts: true,
            binary: true,
            scripts: true,
        }
    }

    pub const fn none() -> Self {
        Self {
            images: false,
            shapes: false,
            sounds: false,
            fonts: false,
            binary: false,
            scripts: false,
        }
    }

    /// Parse a comma-separated list like `"images,shapes,sounds,fonts,binary,scripts"`.
    pub fn from_csv(csv: &str) -> Self {
        let mut f = Self::none();
        for part in csv.split(',').map(str::trim) {
            match part {
                "all" => return Self::all(),
                "images" | "image" => f.images = true,
                "shapes" | "shape" => f.shapes = true,
                "sounds" | "sound" => f.sounds = true,
                "fonts" | "font" => f.fonts = true,
                "binary" | "binarydata" => f.binary = true,
                "scripts" | "script" => f.scripts = true,
                _ => {}
            }
        }
        f
    }
}

/// Summary of a parallel asset extraction run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExtractReport {
    pub images: usize,
    pub shapes: usize,
    pub sounds: usize,
    pub fonts: usize,
    pub binary: usize,
    pub scripts: usize,
    pub errors: Vec<String>,
}

impl ExtractReport {
    pub fn total_extracted(&self) -> usize {
        self.images + self.shapes + self.sounds + self.fonts + self.binary + self.scripts
    }
}

#[derive(Default)]
struct TagExtractOutcome {
    images: usize,
    shapes: usize,
    sounds: usize,
    fonts: usize,
    binary: usize,
    scripts: usize,
    error: Option<String>,
}

/// Extract selected asset categories in parallel using `rayon`.
///
/// Each tag is decoded on demand inside a worker thread, avoiding eager full-SWF heap
/// deserialization. Errors in one tag are captured in [`ExtractReport::errors`] without
/// aborting the rest of the extraction.
pub fn extract_assets(
    index: &SwfIndex,
    out_dir: &Path,
    filter: AssetFilter,
) -> Result<ExtractReport, RffdError> {
    fs::create_dir_all(out_dir)?;
    if filter.images {
        fs::create_dir_all(out_dir.join("images"))?;
    }
    if filter.shapes {
        fs::create_dir_all(out_dir.join("shapes"))?;
    }
    if filter.sounds {
        fs::create_dir_all(out_dir.join("sounds"))?;
    }
    if filter.fonts {
        fs::create_dir_all(out_dir.join("fonts"))?;
    }
    if filter.binary {
        fs::create_dir_all(out_dir.join("binary"))?;
    }
    if filter.scripts {
        fs::create_dir_all(out_dir.join("scripts"))?;
    }

    // Pre-scan optional JpegTables tag (code 8) for legacy DefineBits (code 6).
    let jpeg_tables: Option<Vec<u8>> = if filter.images {
        index
            .tags()
            .iter()
            .find(|t| t.code == 8)
            .and_then(|t| index.raw_tag_payload(t.index))
            .map(<[u8]>::to_vec)
    } else {
        None
    };

    let outcomes: Vec<TagExtractOutcome> = index
        .tags()
        .par_iter()
        .filter(|entry| tag_matches_filter(entry.code, filter))
        .map(|entry| {
            let mut outcome = TagExtractOutcome::default();
            if let Err(err) = extract_single_tag(
                index,
                entry.index,
                out_dir,
                filter,
                jpeg_tables.as_deref(),
                &mut outcome,
            ) {
                outcome.error = Some(format!(
                    "tag #{} ({}, code {}): {err}",
                    entry.index,
                    entry.name(),
                    entry.code
                ));
            }
            outcome
        })
        .collect();

    let mut report = ExtractReport::default();
    for o in outcomes {
        report.images += o.images;
        report.shapes += o.shapes;
        report.sounds += o.sounds;
        report.fonts += o.fonts;
        report.binary += o.binary;
        report.scripts += o.scripts;
        if let Some(err) = o.error {
            report.errors.push(err);
        }
    }

    Ok(report)
}

fn tag_matches_filter(code: u16, filter: AssetFilter) -> bool {
    match code {
        // Images: DefineBits (6), DefineBitsLossless (20), DefineBitsJpeg2 (21),
        // DefineBitsJpeg3 (35), DefineBitsLossless2 (36), DefineBitsJpeg4 (90)
        6 | 20 | 21 | 35 | 36 | 90 => filter.images,
        // Shapes: DefineShape (2), DefineShape2 (22), DefineShape3 (32), DefineShape4 (83)
        2 | 22 | 32 | 83 => filter.shapes,
        // Sounds: DefineSound (14)
        14 => filter.sounds,
        // Fonts: DefineFont (10), DefineFont2 (48), DefineFont3 (75), DefineFont4 (91),
        // DefineFontName (88)
        10 | 48 | 75 | 88 | 91 => filter.fonts,
        // Binary: DefineBinaryData (87)
        87 => filter.binary,
        // Scripts: DoAction (12), DoInitAction (59), DoAbc (72), DoAbc2 (82),
        // plus containers carrying AVM1/clip/button scripts:
        // PlaceObject2 (26), DefineButton2 (34), DefineSprite (39), PlaceObject3 (70)
        12 | 26 | 34 | 39 | 59 | 70 | 72 | 82 => filter.scripts,
        _ => false,
    }
}

fn extract_single_tag(
    index: &SwfIndex,
    tag_index: usize,
    out_dir: &Path,
    filter: AssetFilter,
    jpeg_tables: Option<&[u8]>,
    outcome: &mut TagExtractOutcome,
) -> Result<(), RffdError> {
    let tag = index.decode_tag(tag_index)?;
    let swf_version = index.header().version;

    match tag {
        Tag::DefineShape(shape) if filter.shapes => {
            let svg = shape_to_svg(&shape);
            let path = out_dir
                .join("shapes")
                .join(format!("shape_{}_tag{tag_index}.svg", shape.id));
            fs::write(path, svg)?;
            outcome.shapes += 1;
        }
        Tag::DefineBits { id, jpeg_data } if filter.images => {
            let bytes = combine_jpeg_tables(jpeg_tables, jpeg_data);
            write_encoded_image(out_dir, id, tag_index, &bytes)?;
            outcome.images += 1;
        }
        Tag::DefineBitsJpeg2 { id, jpeg_data } if filter.images => {
            let cleaned = strip_erroneous_jpeg_header(jpeg_data);
            write_encoded_image(out_dir, id, tag_index, cleaned)?;
            outcome.images += 1;
        }
        Tag::DefineBitsJpeg3(j3) if filter.images => {
            let cleaned = strip_erroneous_jpeg_header(j3.data);
            write_encoded_image(out_dir, j3.id, tag_index, cleaned)?;
            outcome.images += 1;
        }
        Tag::DefineBitsLossless(lossless) if filter.images => {
            let png_bytes = lossless_to_png(&lossless)?;
            let path = out_dir
                .join("images")
                .join(format!("image_{}_tag{tag_index}.png", lossless.id));
            fs::write(path, png_bytes)?;
            outcome.images += 1;
        }
        Tag::DefineSound(sound) if filter.sounds => {
            let (ext, data) = extract_sound_bytes(&sound);
            let path = out_dir
                .join("sounds")
                .join(format!("sound_{}_tag{tag_index}.{ext}", sound.id));
            fs::write(path, data)?;
            outcome.sounds += 1;
        }
        Tag::DefineFont(f) if filter.fonts => {
            let meta = serde_json::json!({
                "id": f.id,
                "version": 1,
                "glyph_count": f.glyphs.len(),
            });
            let path = out_dir
                .join("fonts")
                .join(format!("font_{}_tag{tag_index}.json", f.id));
            fs::write(path, serde_json::to_vec_pretty(&meta)?)?;
            outcome.fonts += 1;
        }
        Tag::DefineFont2(f) if filter.fonts => {
            let meta = serde_json::json!({
                "id": f.id,
                "version": f.version,
                "name": f.name.to_str_lossy(swf::UTF_8),
                "language": format!("{:?}", f.language),
                "glyph_count": f.glyphs.len(),
                "has_layout": f.layout.is_some(),
            });
            let path = out_dir
                .join("fonts")
                .join(format!("font_{}_tag{tag_index}.json", f.id));
            fs::write(path, serde_json::to_vec_pretty(&meta)?)?;
            outcome.fonts += 1;
        }
        Tag::DefineFont4(f) if filter.fonts => {
            let meta = serde_json::json!({
                "id": f.id,
                "version": 4,
                "name": f.name.to_str_lossy(swf::UTF_8),
                "is_bold": f.is_bold,
                "is_italic": f.is_italic,
                "cff_bytes": f.data.map_or(0, <[u8]>::len),
            });
            let path = out_dir
                .join("fonts")
                .join(format!("font_{}_tag{tag_index}.json", f.id));
            fs::write(path, serde_json::to_vec_pretty(&meta)?)?;
            outcome.fonts += 1;
        }
        Tag::DefineFontName {
            id,
            name,
            copyright_info,
        } if filter.fonts => {
            let meta = serde_json::json!({
                "id": id,
                "name": name.to_str_lossy(swf::UTF_8),
                "copyright": copyright_info.to_str_lossy(swf::UTF_8),
            });
            let path = out_dir
                .join("fonts")
                .join(format!("fontname_{id}_tag{tag_index}.json"));
            fs::write(path, serde_json::to_vec_pretty(&meta)?)?;
            outcome.fonts += 1;
        }
        Tag::DefineBinaryData(bin) if filter.binary => {
            let path = out_dir
                .join("binary")
                .join(format!("binary_{}_tag{tag_index}.bin", bin.id));
            fs::write(path, bin.data)?;
            outcome.binary += 1;
        }
        Tag::DoAbc(abc_bytes) if filter.scripts => {
            let label = format!("doabc_tag{tag_index}");
            let disasm = disassemble_abc(abc_bytes, &label);
            let path = out_dir.join("scripts").join(format!("{label}.pcode"));
            fs::write(path, disasm.to_pcode_text())?;
            outcome.scripts += 1;
        }
        Tag::DoAbc2(abc) if filter.scripts => {
            let raw_name = abc.name.to_str_lossy(swf::UTF_8);
            let safe_name = sanitize_filename(&raw_name);
            let label = if safe_name.is_empty() {
                format!("doabc2_tag{tag_index}")
            } else {
                format!("doabc2_tag{tag_index}_{safe_name}")
            };
            let disasm = disassemble_abc(abc.data, &label);
            let path = out_dir.join("scripts").join(format!("{label}.pcode"));
            fs::write(path, disasm.to_pcode_text())?;
            outcome.scripts += 1;
        }
        Tag::DoAction(actions) if filter.scripts => {
            let label = format!("doaction_tag{tag_index}");
            let disasm = disassemble_avm1(actions, swf_version, &label);
            let path = out_dir.join("scripts").join(format!("{label}.pcode"));
            fs::write(path, disasm.to_pcode_text())?;
            outcome.scripts += 1;
        }
        Tag::DoInitAction { id, action_data } if filter.scripts => {
            let label = format!("doinitaction_{id}_tag{tag_index}");
            let disasm = disassemble_avm1(action_data, swf_version, &label);
            let path = out_dir.join("scripts").join(format!("{label}.pcode"));
            fs::write(path, disasm.to_pcode_text())?;
            outcome.scripts += 1;
        }
        Tag::DefineButton2(btn) if filter.scripts => {
            for (act_idx, act) in btn.actions.iter().enumerate() {
                if act.action_data.is_empty() {
                    continue;
                }
                let stem = format!("button_{}_tag{tag_index}_action{act_idx}", btn.id);
                let trigger = crate::avm1::format_button_action_trigger(act);
                let label = format!("{stem} [on {trigger}]");
                let disasm = disassemble_avm1(act.action_data, swf_version, &label);
                let path = out_dir.join("scripts").join(format!("{stem}.pcode"));
                fs::write(path, disasm.to_pcode_text())?;
                outcome.scripts += 1;
            }
        }
        Tag::PlaceObject(po) if filter.scripts => {
            for (act_idx, act) in po
                .clip_actions
                .iter()
                .flat_map(|ca| ca.records.iter())
                .enumerate()
            {
                if act.action_data.is_empty() {
                    continue;
                }
                let stem = format!("clipaction_tag{tag_index}_depth{}_{act_idx}", po.depth);
                let trigger = crate::avm1::format_clip_action_trigger(act);
                let label = format!("{stem} [on {trigger}]");
                let disasm = disassemble_avm1(act.action_data, swf_version, &label);
                let path = out_dir.join("scripts").join(format!("{stem}.pcode"));
                fs::write(path, disasm.to_pcode_text())?;
                outcome.scripts += 1;
            }
        }
        Tag::DefineSprite(sprite) if filter.scripts => {
            let mut frame = 1usize;
            for (sub_idx, sub_tag) in sprite.tags.iter().enumerate() {
                match sub_tag {
                    Tag::ShowFrame => frame += 1,
                    Tag::DoAction(actions) => {
                        let label = format!(
                            "sprite_{}_frame{frame}_tag{tag_index}_sub{sub_idx}",
                            sprite.id
                        );
                        let disasm = disassemble_avm1(actions, swf_version, &label);
                        let path = out_dir.join("scripts").join(format!("{label}.pcode"));
                        fs::write(path, disasm.to_pcode_text())?;
                        outcome.scripts += 1;
                    }
                    Tag::DoInitAction { id, action_data } => {
                        let label = format!(
                            "sprite_{}_init{id}_tag{tag_index}_sub{sub_idx}",
                            sprite.id
                        );
                        let disasm = disassemble_avm1(action_data, swf_version, &label);
                        let path = out_dir.join("scripts").join(format!("{label}.pcode"));
                        fs::write(path, disasm.to_pcode_text())?;
                        outcome.scripts += 1;
                    }
                    Tag::PlaceObject(po) => {
                        for (act_idx, act) in po
                            .clip_actions
                            .iter()
                            .flat_map(|ca| ca.records.iter())
                            .enumerate()
                        {
                            if act.action_data.is_empty() {
                                continue;
                            }
                            let stem = format!(
                                "sprite_{}_clip_tag{tag_index}_sub{sub_idx}_{act_idx}",
                                sprite.id
                            );
                            let trigger = crate::avm1::format_clip_action_trigger(act);
                            let label = format!("{stem} [on {trigger}]");
                            let disasm = disassemble_avm1(act.action_data, swf_version, &label);
                            let path = out_dir.join("scripts").join(format!("{stem}.pcode"));
                            fs::write(path, disasm.to_pcode_text())?;
                            outcome.scripts += 1;
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }

    Ok(())
}

fn sanitize_filename(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect()
}

fn strip_erroneous_jpeg_header(data: &[u8]) -> &[u8] {
    if data.starts_with(&[0xFF, 0xD9, 0xFF, 0xD8]) {
        &data[4..]
    } else {
        data
    }
}

fn combine_jpeg_tables(tables: Option<&[u8]>, jpeg_data: &[u8]) -> Vec<u8> {
    let cleaned = strip_erroneous_jpeg_header(jpeg_data);
    match tables {
        Some(t) if t.len() >= 4 && cleaned.len() >= 2 => {
            let mut out = Vec::with_capacity(t.len() + cleaned.len());
            // Strip trailing EOI (FF D9) from tables and leading SOI (FF D8) from image
            let t_end = if t.ends_with(&[0xFF, 0xD9]) {
                t.len() - 2
            } else {
                t.len()
            };
            out.extend_from_slice(&t[..t_end]);
            let d_start = if cleaned.starts_with(&[0xFF, 0xD8]) {
                2
            } else {
                0
            };
            out.extend_from_slice(&cleaned[d_start..]);
            out
        }
        _ => cleaned.to_vec(),
    }
}

fn write_encoded_image(
    out_dir: &Path,
    id: u16,
    tag_index: usize,
    data: &[u8],
) -> Result<(), RffdError> {
    let ext = if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        "png"
    } else if data.starts_with(b"GIF8") {
        "gif"
    } else {
        "jpg"
    };
    let path = out_dir
        .join("images")
        .join(format!("image_{id}_tag{tag_index}.{ext}"));
    fs::write(path, data)?;
    Ok(())
}

/// Maximum lossless bitmap pixel count (16,777,216 pixels = 4096x4096 = 64 MiB RGBA),
/// matching Flash Player's BitmapData pixel limit to prevent OOM on crafted SWFs.
pub const MAX_LOSSLESS_PIXELS: usize = 16 * 1024 * 1024;

/// Convert a premultiplied RGB channel from `DefineBitsLossless2` to straight alpha for PNG.
fn unpremultiply_channel(channel: u8, alpha: u8) -> u8 {
    if alpha == 0 || alpha == 255 {
        return channel;
    }
    let straight = (u16::from(channel) * 255 + u16::from(alpha) / 2) / u16::from(alpha);
    straight.min(255) as u8
}

/// Decode `DefineBitsLossless` / `DefineBitsLossless2` zlib pixel buffer into PNG bytes.
fn lossless_to_png(bmp: &DefineBitsLossless<'_>) -> Result<Vec<u8>, RffdError> {
    let width = u32::from(bmp.width);
    let height = u32::from(bmp.height);
    if width == 0 || height == 0 {
        return Err(RffdError::ImageEncode("zero-dimension lossless bitmap".into()));
    }
    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| RffdError::ImageEncode("bitmap dimensions overflow".into()))?;
    if pixel_count > MAX_LOSSLESS_PIXELS {
        return Err(RffdError::ImageEncode(format!(
            "lossless bitmap {width}x{height} ({pixel_count} px) exceeds safety limit ({MAX_LOSSLESS_PIXELS} px)"
        )));
    }
    let has_alpha = bmp.version == 2;

    let mut raw = Vec::new();
    let max_raw = pixel_count.saturating_mul(4).saturating_add(2048);
    let mut decoder = ZlibDecoder::new(bmp.data.as_ref()).take(max_raw as u64);
    decoder
        .read_to_end(&mut raw)
        .map_err(|e| RffdError::ImageEncode(format!("zlib decode failed: {e}")))?;

    let mut rgba = vec![0u8; pixel_count.saturating_mul(4)];

    match bmp.format {
        BitmapFormat::ColorMap8 { num_colors } => {
            let color_count = usize::from(num_colors) + 1;
            let entry_bytes = if has_alpha { 4 } else { 3 };
            let palette_len = color_count * entry_bytes;
            let row_stride = (width as usize + 3) & !3;
            for y in 0..(height as usize) {
                let row_start = palette_len + y * row_stride;
                for x in 0..(width as usize) {
                    let idx = raw.get(row_start + x).copied().unwrap_or(0) as usize;
                    let p_off = idx * entry_bytes;
                    let dst = (y * width as usize + x) * 4;
                    if let Some(p) = raw.get(p_off..p_off + entry_bytes) {
                        if has_alpha {
                            let a = p[3];
                            rgba[dst] = unpremultiply_channel(p[0], a);
                            rgba[dst + 1] = unpremultiply_channel(p[1], a);
                            rgba[dst + 2] = unpremultiply_channel(p[2], a);
                            rgba[dst + 3] = a;
                        } else {
                            rgba[dst] = p[0];
                            rgba[dst + 1] = p[1];
                            rgba[dst + 2] = p[2];
                            rgba[dst + 3] = 255;
                        }
                    }
                }
            }
        }
        BitmapFormat::Rgb15 => {
            let row_stride = ((width as usize) * 2 + 3) & !3;
            for y in 0..(height as usize) {
                let row_start = y * row_stride;
                for x in 0..(width as usize) {
                    let off = row_start + x * 2;
                    let px = match raw.get(off..off + 2) {
                        Some(b) => u16::from_be_bytes([b[0], b[1]]),
                        None => 0,
                    };
                    let r = (((px >> 10) & 0x1f) as u8) << 3;
                    let g = (((px >> 5) & 0x1f) as u8) << 3;
                    let b = ((px & 0x1f) as u8) << 3;
                    let dst = (y * width as usize + x) * 4;
                    rgba[dst] = r;
                    rgba[dst + 1] = g;
                    rgba[dst + 2] = b;
                    rgba[dst + 3] = 255;
                }
            }
        }
        BitmapFormat::Rgb32 => {
            for y in 0..(height as usize) {
                for x in 0..(width as usize) {
                    let src = (y * width as usize + x) * 4;
                    let dst = src;
                    if let Some(p) = raw.get(src..src + 4) {
                        // SWF stores XRGB (v1) or premultiplied ARGB (v2)
                        if has_alpha {
                            let a = p[0];
                            rgba[dst] = unpremultiply_channel(p[1], a);
                            rgba[dst + 1] = unpremultiply_channel(p[2], a);
                            rgba[dst + 2] = unpremultiply_channel(p[3], a);
                            rgba[dst + 3] = a;
                        } else {
                            rgba[dst] = p[1];
                            rgba[dst + 1] = p[2];
                            rgba[dst + 2] = p[3];
                            rgba[dst + 3] = 255;
                        }
                    }
                }
            }
        }
    }

    let mut png_buf = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png_buf, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| RffdError::ImageEncode(e.to_string()))?;
        writer
            .write_image_data(&rgba)
            .map_err(|e| RffdError::ImageEncode(e.to_string()))?;
    }
    Ok(png_buf)
}

fn extract_sound_bytes(sound: &swf::Sound<'_>) -> (&'static str, Vec<u8>) {
    match sound.format.compression {
        AudioCompression::Mp3 => {
            // DefineSound MP3 payload begins with a 2-byte signed seek-samples prefix.
            let mp3 = sound.data.get(2..).unwrap_or(sound.data);
            ("mp3", mp3.to_vec())
        }
        AudioCompression::Adpcm => ("adpcm", sound.data.to_vec()),
        AudioCompression::Uncompressed | AudioCompression::UncompressedUnknownEndian => {
            // Wrap uncompressed PCM in a minimal RIFF/WAVE header.
            let channels: u16 = if sound.format.is_stereo { 2 } else { 1 };
            let bits_per_sample: u16 = if sound.format.is_16_bit { 16 } else { 8 };
            let sample_rate = u32::from(sound.format.sample_rate);
            let byte_rate = sample_rate * u32::from(channels) * u32::from(bits_per_sample / 8);
            let block_align = channels * (bits_per_sample / 8);
            let data_len = sound.data.len() as u32;

            let mut wav = Vec::with_capacity(44 + sound.data.len());
            wav.extend_from_slice(b"RIFF");
            wav.extend_from_slice(&(36u32.saturating_add(data_len)).to_le_bytes());
            wav.extend_from_slice(b"WAVE");
            wav.extend_from_slice(b"fmt ");
            wav.extend_from_slice(&16u32.to_le_bytes());
            wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
            wav.extend_from_slice(&channels.to_le_bytes());
            wav.extend_from_slice(&sample_rate.to_le_bytes());
            wav.extend_from_slice(&byte_rate.to_le_bytes());
            wav.extend_from_slice(&block_align.to_le_bytes());
            wav.extend_from_slice(&bits_per_sample.to_le_bytes());
            wav.extend_from_slice(b"data");
            wav.extend_from_slice(&data_len.to_le_bytes());
            wav.extend_from_slice(sound.data);
            ("wav", wav)
        }
        _ => ("raw", sound.data.to_vec()),
    }
}
