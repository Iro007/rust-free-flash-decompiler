use rffd_core::{CompressionKind, SwfEditor, SwfIndex};
use std::{fs, process::Command};
use swf::{Compression, DefineBinaryData, Fixed8, Header, Rectangle, Tag};

#[test]
fn staged_replacements_are_all_or_nothing() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source.swf");
    let header = Header {
        version: 9,
        compression: Compression::None,
        stage_size: Rectangle::default(),
        frame_rate: Fixed8::from_f32(24.),
        num_frames: 1,
    };
    let mut original = Vec::new();
    swf::write::write_swf(
        &header,
        &[
            Tag::DefineBinaryData(DefineBinaryData {
                id: 7,
                data: b"sample",
            }),
            Tag::DoAction(&[7, 0]),
            Tag::ShowFrame,
        ],
        &mut original,
    )?;
    fs::write(&source, &original)?;
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rffd"))
            .current_dir(dir.path())
            .args(args)
            .output()
    };
    let tags = run(&["tags", "source.swf", "--json"])?;
    assert!(tags.status.success());
    let tags: Vec<rffd_core::TagEntry> = serde_json::from_slice(&tags.stdout)?;
    assert_eq!(tags[1].code, 12);
    let dump = ["dump", "source.swf", "--tag", "0", "-o", "data.bin"];
    assert!(run(&dump)?.status.success());
    assert_eq!(fs::read(dir.path().join("data.bin"))?, b"sample");
    assert!(!run(&dump)?.status.success());
    fs::write(dir.path().join("new=data.bin"), [12; 130])?;
    let edit = [
        "edit",
        "source.swf",
        "--compression",
        "ZWS",
        "--swf-version",
        "13",
        "--replace",
        "0=new=data.bin",
        "--replace",
        "1=data.bin",
        "-o",
        "out.swf",
    ];
    assert!(!run(&edit)?.status.success());
    let out = dir.path().join("out.swf");
    assert!(!out.exists());
    fs::write(dir.path().join("data.bin"), [6, 0])?;
    assert!(run(&edit)?.status.success());
    let saved = SwfEditor::new(SwfIndex::open(&out)?);
    assert_eq!(saved.movie().header().compression, CompressionKind::Lzma);
    assert_eq!(saved.movie().tags()[0].code, 69);
    assert_eq!(saved.original_item(1)?.as_ref(), &[12; 130]);
    assert_eq!(saved.original_item(2)?.as_ref(), &[6, 0]);
    assert!(!run(&edit)?.status.success());
    assert_eq!(fs::read(source)?, original);
    Ok(())
}
