use crate::{
    BitmapLibrary, RffdError, SwfIndex, TagEntry, bitmap::is_bitmap, scripts::is_script_tag,
    svg::shape_to_svg_with_bitmaps,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{fs, io::Write, path::Path};
use swf::{AudioCompression, Tag};

pub use crate::bitmap::MAX_BITMAP_PIXELS as MAX_LOSSLESS_PIXELS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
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

    fn matches(self, code: u16) -> bool {
        match code {
            2 | 22 | 32 | 83 => self.shapes,
            14 => self.sounds,
            10 | 48 | 75 | 88 | 91 => self.fonts,
            87 => self.binary,
            _ => (self.images && is_bitmap(code)) || (self.scripts && is_script_tag(code)),
        }
    }
}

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

    fn merge(mut self, other: Self) -> Self {
        self.images += other.images;
        self.shapes += other.shapes;
        self.sounds += other.sounds;
        self.fonts += other.fonts;
        self.binary += other.binary;
        self.scripts += other.scripts;
        self.errors.extend(other.errors);
        self
    }
}

/// Workers only hold decoded data for their current tag.
pub fn extract_assets(
    index: &SwfIndex,
    out_dir: &Path,
    filter: AssetFilter,
) -> Result<ExtractReport, RffdError> {
    fs::create_dir_all(out_dir)?;
    for (enabled, subdir) in [
        (filter.images, "images"),
        (filter.shapes, "shapes"),
        (filter.sounds, "sounds"),
        (filter.fonts, "fonts"),
        (filter.binary, "binary"),
        (filter.scripts, "scripts"),
    ] {
        if enabled {
            fs::create_dir_all(out_dir.join(subdir))?;
        }
    }
    let bitmaps = BitmapLibrary::new(index);
    Ok(index
        .tags()
        .par_iter()
        .filter(|tag| filter.matches(tag.code))
        .fold(ExtractReport::default, |mut report, entry| {
            if let Err(err) = extract_tag(index, entry, out_dir, &bitmaps, &mut report) {
                report.errors.push(format!(
                    "tag #{} ({}, code {}): {err}",
                    entry.index,
                    entry.name(),
                    entry.code
                ));
            }
            report
        })
        .reduce(ExtractReport::default, ExtractReport::merge))
}

fn extract_tag(
    movie: &SwfIndex,
    entry: &TagEntry,
    dir: &Path,
    bitmaps: &BitmapLibrary<'_>,
    report: &mut ExtractReport,
) -> Result<(), RffdError> {
    let i = entry.index;
    if is_bitmap(entry.code) {
        let bitmap = bitmaps.at_tag(i)?;
        let name = format!("image_{}_tag{i}.{}", bitmap.id, bitmap.extension());
        fs::write(dir.join("images").join(name), &bitmap.data)?;
        report.images += 1;
    } else if is_script_tag(entry.code) {
        for script in movie.scripts_at(i)? {
            let (text, errors) = script.pcode();
            let name = format!("{}.pcode", script.stem);
            fs::write(dir.join("scripts").join(name), text)?;
            if errors > 0 {
                report
                    .errors
                    .push(format!("{}: {errors} disassembly faults", script.stem));
            }
            report.scripts += 1;
        }
    } else {
        match movie.decode_tag(i)? {
            Tag::DefineShape(shape) => {
                let name = format!("shape_{}_tag{i}.svg", shape.id);
                fs::write(
                    dir.join("shapes").join(name),
                    shape_to_svg_with_bitmaps(&shape, bitmaps)?,
                )?;
                report.shapes += 1;
            }
            Tag::DefineSound(sound) => {
                write_sound(&dir.join("sounds"), &sound, i)?;
                report.sounds += 1;
            }
            Tag::DefineBinaryData(bin) => {
                let name = format!("binary_{}_tag{i}.bin", bin.id);
                fs::write(dir.join("binary").join(name), bin.data)?;
                report.binary += 1;
            }
            tag => {
                let (prefix, id, meta) = match tag {
                    Tag::DefineFont(f) => (
                        "font",
                        f.id,
                        json!({
                            "id": f.id, "version": 1, "glyph_count": f.glyphs.len(),
                        }),
                    ),
                    Tag::DefineFont2(f) => (
                        "font",
                        f.id,
                        json!({
                            "id": f.id, "version": f.version, "name": f.name.to_str_lossy(swf::UTF_8),
                            "language": format!("{:?}", f.language), "glyph_count": f.glyphs.len(),
                            "has_layout": f.layout.is_some(),
                        }),
                    ),
                    Tag::DefineFont4(f) => (
                        "font",
                        f.id,
                        json!({
                            "id": f.id, "version": 4, "name": f.name.to_str_lossy(swf::UTF_8),
                            "is_bold": f.is_bold, "is_italic": f.is_italic,
                            "cff_bytes": f.data.map_or(0, <[u8]>::len),
                        }),
                    ),
                    Tag::DefineFontName {
                        id,
                        name,
                        copyright_info,
                    } => (
                        "fontname",
                        id,
                        json!({
                            "id": id, "name": name.to_str_lossy(swf::UTF_8),
                            "copyright": copyright_info.to_str_lossy(swf::UTF_8),
                        }),
                    ),
                    _ => return Err(RffdError::InvalidMovie("unexpected asset type".into())),
                };
                let name = format!("{prefix}_{id}_tag{i}.json");
                fs::write(
                    dir.join("fonts").join(name),
                    serde_json::to_vec_pretty(&meta)?,
                )?;
                report.fonts += 1;
            }
        }
    }
    Ok(())
}

fn write_sound(dir: &Path, sound: &swf::Sound<'_>, tag: usize) -> Result<(), RffdError> {
    let (ext, data) = match sound.format.compression {
        AudioCompression::Mp3 => (
            "mp3",
            sound
                .data
                .get(2..)
                .ok_or(RffdError::Truncated { offset: 2 })?,
        ),
        AudioCompression::Adpcm => ("adpcm", sound.data),
        AudioCompression::Uncompressed | AudioCompression::UncompressedUnknownEndian => {
            ("wav", sound.data)
        }
        _ => ("raw", sound.data),
    };
    let mut file = fs::File::create(dir.join(format!("sound_{}_tag{tag}.{ext}", sound.id)))?;
    if ext == "wav" {
        let channels: u16 = if sound.format.is_stereo { 2 } else { 1 };
        let bits: u16 = if sound.format.is_16_bit { 16 } else { 8 };
        let rate = u32::from(sound.format.sample_rate);
        let block = channels * (bits / 8);
        let data_len = data.len() as u32;
        let mut header = Vec::with_capacity(44);
        header.extend_from_slice(b"RIFF");
        header.extend_from_slice(&(36u32.saturating_add(data_len)).to_le_bytes());
        header.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0");
        header.extend_from_slice(&channels.to_le_bytes());
        header.extend_from_slice(&rate.to_le_bytes());
        header.extend_from_slice(&(rate * u32::from(block)).to_le_bytes());
        header.extend_from_slice(&block.to_le_bytes());
        header.extend_from_slice(&bits.to_le_bytes());
        header.extend_from_slice(b"data");
        header.extend_from_slice(&data_len.to_le_bytes());
        file.write_all(&header)?;
    }
    file.write_all(data)?;
    Ok(())
}
