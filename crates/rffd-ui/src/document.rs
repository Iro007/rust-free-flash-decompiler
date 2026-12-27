use eframe::egui::ColorImage;
use resvg::{tiny_skia, usvg};
use rffd_core::{
    AssetFilter, BitmapLibrary, CompressionKind, Replacement, SwfEditor, SwfIndex, extract_assets,
    scripts::is_script_tag, shape_to_svg_with_bitmaps, tag_code_name,
};
use rffd_decompiler::SourceOptions;
use rffd_deobf::DeobfPipeline;
use rffd_unpack::{UnpackLimits, extract_nested};
use std::{
    borrow::Cow,
    fmt::Write as _,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub struct Document {
    pub path: PathBuf,
    pub editor: SwfEditor,
    pub histogram: Vec<(&'static str, usize)>,
}

impl Document {
    pub fn open(path: PathBuf) -> Result<Self> {
        let path = std::path::absolute(path)?;
        let movie = SwfIndex::open(&path)?;
        let mut histogram: Vec<_> = movie.tag_histogram().into_iter().collect();
        histogram.sort_by_key(|&(_, count)| std::cmp::Reverse(count));
        Ok(Self {
            path,
            editor: SwfEditor::new(movie),
            histogram,
        })
    }

    pub fn dirty(&self) -> bool {
        self.editor.changes().len() != 0
    }

    pub fn title(&self) -> String {
        self.path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Group {
    #[default]
    All,
    Art,
    Code,
    Data,
    Edited,
}

pub fn may_have_scripts(code: u16, payload: &[u8]) -> bool {
    match code {
        26 | 70 | 94 => payload.first().is_some_and(|b| b & 0x80 != 0),
        _ => is_script_tag(code),
    }
}

impl Group {
    pub fn matches(self, code: u16, changed: bool) -> bool {
        match self {
            Self::All => true,
            Self::Art => matches!(
                Replacement::for_code(code),
                Some(Replacement::Image | Replacement::Shape)
            ),
            Self::Code => is_script_tag(code),
            Self::Data => code == 87,
            Self::Edited => changed,
        }
    }

    pub fn filter(self, editor: &SwfEditor, search: &str) -> Vec<u32> {
        let term = search.trim().to_ascii_lowercase();
        if term.is_empty() {
            match self {
                Self::All => return (0..editor.movie().tags().len() as u32).collect(),
                Self::Edited => return editor.changes().map(|i| i as u32).collect(),
                _ => {}
            }
        }
        let index = term.strip_prefix('#').and_then(|i| i.parse().ok());
        let code = term.parse().ok();
        let names: [bool; 1024] = std::array::from_fn(|i| {
            if let Some(exact) = term.strip_prefix('=') {
                return tag_code_name(i as u16).eq_ignore_ascii_case(exact);
            }
            term.is_empty()
                || (code.is_none()
                    && index.is_none()
                    && tag_code_name(i as u16).to_ascii_lowercase().contains(&term))
        });
        editor
            .movie()
            .tags()
            .iter()
            .filter(|t| {
                let changed = editor.changed(t.index);
                let current = if changed {
                    editor.payload(t.index).map_or(t.code, |p| p.0)
                } else {
                    t.code
                };
                self.matches(current, changed)
                    && (index == Some(t.index) || code == Some(current) || names[current as usize])
                    && (self != Self::Code
                        || match current {
                            7 | 26 | 34 | 39 | 70 | 94 => {
                                editor
                                    .payload(t.index)
                                    .is_ok_and(|(_, data)| may_have_scripts(current, data))
                                    && editor
                                        .scripts_at(t.index)
                                        .is_ok_and(|scripts| !scripts.is_empty())
                            }
                            _ => true,
                        })
            })
            .map(|t| t.index as u32)
            .collect()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum View {
    Source,
    Pcode,
    Art,
    #[default]
    Hex,
}

impl View {
    pub fn for_tag(code: u16, payload: &[u8]) -> Self {
        if Group::Art.matches(code, false) {
            Self::Art
        } else if may_have_scripts(code, payload) {
            Self::Source
        } else {
            Self::Hex
        }
    }
}

pub enum Outcome {
    Opened(Document),
    Replaced(SwfEditor),
    Message(String),
    Text { content: Arc<str>, stats: String },
    Image { pixels: ColorImage, stats: String },
}

pub enum Action {
    Open,
    Dump(usize, Option<usize>),
    Svg(usize),
    Replace(usize, Option<usize>),
    WriteText(Arc<str>),
    Export,
    Unpack,
    Save(CompressionKind, u8),
}

impl Action {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Open => "Open movie",
            Self::Dump(..) => "Extract item",
            Self::Svg(_) => "Export shape as SVG",
            Self::Replace(..) => "Replace from file",
            Self::WriteText(_) => "Save listing",
            Self::Export => "Export assets to an empty folder",
            Self::Unpack => "Unpack movies to an empty folder",
            Self::Save(..) => "Save verified copy",
        }
    }

    pub fn run(self, path: PathBuf, editor: Option<SwfEditor>) -> Result<Outcome> {
        if matches!(self, Self::Open) {
            return Ok(Outcome::Opened(Document::open(path)?));
        }
        let mut editor = editor.ok_or("Open a movie first")?;
        let message = match self {
            Self::Open => return Err("Missing source".into()),
            Self::Save(codec, version) => {
                editor.save_with_version(&path, codec, version)?;
                return Ok(Outcome::Opened(Document::open(path)?));
            }
            Self::Replace(tag, method) => {
                editor.replace_file(tag, method, &path)?;
                return Ok(Outcome::Replaced(editor));
            }
            Self::Dump(tag, method) => {
                let bytes = match method {
                    Some(i) => Cow::Borrowed(editor.method_code(tag, i)?),
                    None => editor.item(tag)?,
                };
                write_new(&path, &bytes)?;
                format!("Extracted {} bytes", bytes.len())
            }
            Self::WriteText(s) => {
                write_new(&path, s.as_bytes())?;
                "Saved listing".to_owned()
            }
            Self::Svg(tag) => {
                let swf::Tag::DefineShape(shape) = editor.decode_tag(tag)? else {
                    return Err("Not a shape".into());
                };
                let svg = shape_to_svg_with_bitmaps(&shape, &BitmapLibrary::for_editor(&editor))?;
                write_new(&path, svg.as_bytes())?;
                "Exported SVG".to_owned()
            }
            Self::Export | Self::Unpack if editor.changes().len() > 0 => {
                return Err("Save or revert your edits before bulk export".into());
            }
            Self::Export => {
                if fs::read_dir(&path)?.next().is_some() {
                    return Err("Choose an empty directory for asset export".into());
                }
                let report = extract_assets(editor.movie(), &path, AssetFilter::all())?;
                format!(
                    "Exported {} assets, {} errors",
                    report.total_extracted(),
                    report.errors.len()
                )
            }
            Self::Unpack => {
                let report = extract_nested(editor.movie(), &path, UnpackLimits::default())?;
                let unique = report
                    .movies
                    .iter()
                    .filter(|m| m.duplicate_of.is_none())
                    .count();
                let stop = report
                    .stopped
                    .map_or(String::new(), |reason| format!("; limit: {reason}"));
                format!(
                    "Unpacked {unique} movies, {} issues{stop}",
                    report.issues.len()
                )
            }
        };
        Ok(Outcome::Message(format!(
            "{message}   /   {}",
            path.display()
        )))
    }
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = fs::File::create_new(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

pub fn preview(editor: SwfEditor, tag: usize, view: View, clean: bool) -> Result<Outcome> {
    match view {
        View::Art => artwork(&editor, tag),
        View::Source | View::Pcode => listing(&editor, tag, view, clean),
        View::Hex => Err("Hex views read the indexed payload directly".into()),
    }
}

fn listing(editor: &SwfEditor, tag: usize, view: View, clean: bool) -> Result<Outcome> {
    let pipeline = DeobfPipeline::default();
    let options = SourceOptions {
        transform: clean.then_some(&pipeline),
        ..Default::default()
    };
    let scripts = editor.scripts_at(tag)?;
    if scripts.is_empty() {
        return Err("No script in this record. Select Hex to inspect the payload.".into());
    }
    let mut errors = 0;
    let mut warnings = 0;
    let mut text = String::new();
    for script in &scripts {
        if view == View::Source {
            let report = options.decompile(script);
            errors += report.errors;
            warnings += report.diagnostics.iter().filter(|d| !d.error).count();
            for unit in report.files {
                writeln!(
                    text,
                    "// {}  /  {}\n{}",
                    script.label(),
                    unit.name,
                    unit.source
                )?;
                check_length(&text)?;
            }
        } else {
            let (source, count) = script.pcode();
            errors += count;
            text.push_str(&source);
            check_length(&text)?;
        }
    }
    let stats = format!(
        "{} scripts    ·    {errors} errors    ·    {warnings} warnings",
        scripts.len()
    );
    Ok(Outcome::Text {
        content: text.into(),
        stats,
    })
}

fn check_length(text: &str) -> Result<()> {
    if text.len() > 8 << 20 {
        return Err("Listing exceeds the 8 MiB preview limit. Use the CLI for full output.".into());
    }
    Ok(())
}

fn artwork(editor: &SwfEditor, tag: usize) -> Result<Outcome> {
    let library = BitmapLibrary::for_editor(editor);
    let (code, payload) = editor.payload(tag)?;
    if Replacement::for_code(code) == Some(Replacement::Image) {
        let bitmap = library.at_tag(tag)?;
        let image = bitmap.rgba()?;
        let (w, h) = image.dimensions();
        let stats = format!("Bitmap #{}    ·    {w} × {h} px", bitmap.id);
        let preview = if w.max(h) > 2048 {
            image::DynamicImage::ImageRgba8(image)
                .thumbnail(2048, 2048)
                .into_rgba8()
        } else {
            image
        };
        let size = [preview.width() as usize, preview.height() as usize];
        return Ok(Outcome::Image {
            pixels: ColorImage::from_rgba_unmultiplied(size, preview.as_raw()),
            stats,
        });
    }
    if payload.len() > 4 << 20 {
        return Err("Shape exceeds the 4 MiB preview limit".into());
    }
    let swf::Tag::DefineShape(shape) = editor.decode_tag(tag)? else {
        return Err("Not a shape".into());
    };
    let svg = shape_to_svg_with_bitmaps(&shape, &library)?;
    let tree = usvg::Tree::from_str(&svg, &usvg::Options::default())?;
    let size = tree.size();
    let scale = (1536.0 / size.width().max(size.height())).min(4.);
    let w = (size.width() * scale).ceil().max(1.) as u32;
    let h = (size.height() * scale).ceil().max(1.) as u32;
    let mut pixmap = tiny_skia::Pixmap::new(w, h).ok_or("Invalid shape size")?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let stats = format!(
        "Shape #{}    ·    {:.1} × {:.1} px",
        shape.id,
        size.width(),
        size.height()
    );
    let pixels = ColorImage::from_rgba_premultiplied([w as usize, h as usize], pixmap.data());
    Ok(Outcome::Image { pixels, stats })
}

#[cfg(test)]
mod tests {
    use super::*;
    use swf::{Compression, DefineBinaryData, Fixed8, Header, Rectangle, Tag};

    #[test]
    fn bare_file_name_has_a_browsable_parent() -> Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(".")?;
        file.write_all(b"FWS\x06\x10\0\0\0\x08\0\0\x18\x01\0\0\0")?;
        let movie = Document::open(file.path().file_name().ok_or("filename")?.into())?;
        assert_eq!(
            movie.path.parent(),
            Some(std::env::current_dir()?.as_path())
        );
        Ok(())
    }

    #[test]
    fn scripts_filter_checks_for_clip_actions_and_sprite_code() -> Result<()> {
        let mut file = tempfile::NamedTempFile::new()?;
        swf::write::write_swf(
            &Header {
                compression: Compression::None,
                version: 14,
                stage_size: Rectangle::default(),
                frame_rate: Fixed8::from_f32(24.),
                num_frames: 1,
            },
            &[
                Tag::Unknown {
                    tag_code: 26,
                    data: &[2, 1, 0, 1, 0],
                },
                Tag::Unknown {
                    tag_code: 70,
                    data: &[2, 0, 1, 0, 1, 0],
                },
                Tag::Unknown {
                    tag_code: 94,
                    data: &[2, 0, 1, 0, 1, 0],
                },
                Tag::Unknown {
                    tag_code: 26,
                    data: &[
                        0x82, 1, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 7, 0, 0, 0, 0,
                        0,
                    ],
                },
                Tag::DefineSprite(swf::Sprite {
                    id: 1,
                    num_frames: 1,
                    tags: vec![Tag::ShowFrame],
                }),
                Tag::DefineSprite(swf::Sprite {
                    id: 2,
                    num_frames: 1,
                    tags: vec![Tag::DoAction(&[7, 0]), Tag::ShowFrame],
                }),
                Tag::ShowFrame,
            ],
            &mut file,
        )?;
        let doc = Document::open(file.path().to_owned())?;
        assert_eq!(Group::Code.filter(&doc.editor, ""), [3, 5]);
        assert_eq!(Group::Code.filter(&doc.editor, "place"), [3]);
        assert_eq!(View::for_tag(26, &[2, 1, 0, 1, 0]), View::Hex);
        Ok(())
    }

    #[test]
    fn preview_and_save_share_the_staged_movie() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("in.swf");
        let header = Header {
            compression: Compression::None,
            version: 14,
            stage_size: Rectangle::default(),
            frame_rate: Fixed8::from_f32(24.),
            num_frames: 1,
        };
        swf::write::write_swf(
            &header,
            &[
                Tag::DefineBinaryData(DefineBinaryData {
                    id: 3,
                    data: b"test",
                }),
                Tag::DoAction(&[7, 0]),
                Tag::ShowFrame,
            ],
            fs::File::create(&source)?,
        )?;
        let doc = Document::open(source)?;
        assert_eq!(Group::Code.filter(&doc.editor, "action"), [1]);
        assert_eq!(Group::Data.filter(&doc.editor, "#0"), [0]);
        assert_eq!(Group::All.filter(&doc.editor, "12"), [1]);
        assert_eq!(Group::All.filter(&doc.editor, "=DoAction"), [1]);
        assert!(Group::All.filter(&doc.editor, "=Do").is_empty());
        assert_eq!(Group::All.filter(&doc.editor, "Do"), [1]);
        let out = dir.path().join("all");
        fs::create_dir(&out)?;
        Action::Export.run(out.clone(), Some(doc.editor.clone()))?;
        assert!(Action::Export.run(out, Some(doc.editor.clone())).is_err());
        let dump = dir.path().join("blob.bin");
        Action::Dump(0, None).run(dump.clone(), Some(doc.editor.clone()))?;
        assert_eq!(fs::read(&dump)?, b"test");
        assert!(
            Action::Dump(1, None)
                .run(dump, Some(doc.editor.clone()))
                .is_err()
        );
        let patch = dir.path().join("play.bin");
        fs::write(&patch, [6, 0])?;
        let Outcome::Replaced(edited) =
            Action::Replace(1, None).run(patch, Some(doc.editor.clone()))?
        else {
            return Err("missing staged edit".into());
        };
        assert_eq!(Group::Edited.filter(&edited, ""), [1]);
        let Outcome::Text { content, .. } = preview(edited.clone(), 1, View::Source, true)? else {
            return Err("missing source".into());
        };
        assert!(content.contains("play("), "{content}");
        let Outcome::Text { content: pcode, .. } = preview(edited.clone(), 1, View::Pcode, false)?
        else {
            return Err("missing p-code".into());
        };
        assert!(pcode.to_lowercase().contains("play"));
        assert!(
            Action::Export
                .run(dir.path().into(), Some(edited.clone()))
                .is_err()
        );
        let target = dir.path().join("saved.swf");
        let Outcome::Opened(saved) =
            Action::Save(CompressionKind::Zlib, 14).run(target, Some(edited))?
        else {
            return Err("missing saved movie".into());
        };
        assert!(!saved.dirty());
        assert_eq!(saved.editor.item(1)?.as_ref(), &[6, 0]);
        assert_eq!(doc.editor.item(1)?.as_ref(), &[7, 0]);
        let ctx = eframe::egui::Context::default();
        let mut app = crate::App::init(&ctx);
        app.doc = Some(saved);
        app.filter();
        for selected in [None, Some(0), Some(1)] {
            app.inspector.tag = selected;
            if selected == Some(1) {
                app.inspector.view = View::Source;
                app.inspector.preview = crate::Preview::listing(Arc::clone(&content));
            }
            let output = ctx.run(Default::default(), |ctx| app.draw(ctx));
            assert!(!output.shapes.is_empty());
        }
        Ok(())
    }
}
