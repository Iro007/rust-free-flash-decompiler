use flate2::Compression;
use flate2::write::ZlibEncoder;
use rffd_core::{
    AssetFilter, AvmKind, BitmapLibrary, CompressionKind, SwfEditor, SwfIndex, disassemble_abc,
    disassemble_avm1, extract_assets, shape_to_svg,
};
use std::io::Write;
use swf::{
    AudioCompression, BitmapFormat, Color, Compression as SwfCompression, DefineBinaryData,
    DefineBitsLossless, FileAttributes, FillStyle, Fixed8, Header, LineStyle, Point, PointDelta,
    Rectangle, Shape, ShapeFlag, ShapeRecord, ShapeStyles, Sound, SoundFormat, StyleChangeData,
    Tag, Twips,
};

fn build_test_swf(compression: SwfCompression) -> Vec<u8> {
    let shape = Box::new(Shape {
        version: 3,
        id: 1,
        shape_bounds: Rectangle {
            x_min: Twips::ZERO,
            x_max: Twips::from_pixels(100.0),
            y_min: Twips::ZERO,
            y_max: Twips::from_pixels(80.0),
        },
        edge_bounds: Rectangle {
            x_min: Twips::ZERO,
            x_max: Twips::from_pixels(100.0),
            y_min: Twips::ZERO,
            y_max: Twips::from_pixels(80.0),
        },
        flags: ShapeFlag::empty(),
        styles: ShapeStyles {
            fill_styles: vec![FillStyle::Color(Color::from_rgb(0xFF0000, 255))],
            line_styles: vec![
                LineStyle::new()
                    .with_width(Twips::from_pixels(1.0))
                    .with_color(Color::BLACK),
            ],
        },
        shape: vec![
            ShapeRecord::StyleChange(Box::new(StyleChangeData {
                move_to: Some(Point::new(Twips::ZERO, Twips::ZERO)),
                fill_style_0: Some(1),
                fill_style_1: None,
                line_style: Some(1),
                new_styles: None,
            })),
            ShapeRecord::StraightEdge {
                delta: PointDelta::new(Twips::from_pixels(100.0), Twips::ZERO),
            },
            ShapeRecord::StraightEdge {
                delta: PointDelta::new(Twips::ZERO, Twips::from_pixels(80.0)),
            },
        ],
    });

    // 4x4 ARGB lossless bitmap
    let pixels = vec![255u8; 4 * 4 * 4];
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
    let _ = enc.write_all(&pixels);
    let bmp_zlib = enc.finish().unwrap_or_default();

    let pcm = vec![0u8; 64];
    let bin = b"test_binary_payload".to_vec();
    let avm1 = vec![0x07u8, 0x00]; // Stop, End

    let tags = vec![
        Tag::FileAttributes(FileAttributes::empty()),
        Tag::DefineShape(shape),
        Tag::DefineBitsLossless(DefineBitsLossless {
            version: 2,
            id: 2,
            format: BitmapFormat::Rgb32,
            width: 4,
            height: 4,
            data: std::borrow::Cow::Borrowed(&bmp_zlib),
        }),
        Tag::DefineSound(Sound {
            id: 3,
            format: SoundFormat {
                compression: AudioCompression::Uncompressed,
                sample_rate: 11025,
                is_stereo: false,
                is_16_bit: true,
            },
            num_samples: 32,
            data: &pcm,
        }),
        Tag::DefineBinaryData(DefineBinaryData { id: 4, data: &bin }),
        Tag::DoAction(&avm1),
        Tag::ShowFrame,
    ];

    let header = Header {
        compression,
        version: 10,
        stage_size: Rectangle {
            x_min: Twips::ZERO,
            x_max: Twips::from_pixels(550.0),
            y_min: Twips::ZERO,
            y_max: Twips::from_pixels(400.0),
        },
        frame_rate: Fixed8::from_f32(24.0),
        num_frames: 1,
    };

    let mut out = Vec::new();
    let _ = swf::write::write_swf(&header, &tags, &mut out);
    out
}

#[test]
fn upgrading_legacy_movies_inserts_file_attributes_before_edits()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let mut movie = Vec::new();
    swf::write::write_swf(
        &Header {
            version: 6,
            compression: SwfCompression::None,
            stage_size: Rectangle::default(),
            frame_rate: Fixed8::from_f32(24.),
            num_frames: 1,
        },
        &[Tag::DoAction(&[7, 0]), Tag::ShowFrame],
        &mut movie,
    )?;
    let mut editor = SwfEditor::new(SwfIndex::from_bytes(&movie)?);
    editor.replace(0, &[6, 0])?;
    for (version, codec) in [
        (7, CompressionKind::None),
        (8, CompressionKind::Zlib),
        (13, CompressionKind::Lzma),
    ] {
        let path = dir.path().join(format!("{version}.swf"));
        editor.save_with_version(&path, codec, version)?;
        let result = SwfIndex::open(path)?;
        let offset = usize::from(version >= 8);
        assert_eq!(result.tags().len(), editor.movie().tags().len() + offset);
        if offset != 0 {
            assert_eq!(
                result.decode_tag(0)?,
                Tag::FileAttributes(FileAttributes::empty())
            );
        }
        assert_eq!(result.raw_tag_payload(offset), Some([6, 0].as_slice()));
        assert_eq!(
            result.raw_tag_record(offset + 1),
            editor.movie().raw_tag_record(1)
        );
    }
    Ok(())
}

#[test]
fn edit_preserves_original_records_and_refuses_to_overwrite()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    for (i, codec) in [
        SwfCompression::None,
        SwfCompression::Zlib,
        SwfCompression::Lzma,
    ]
    .into_iter()
    .enumerate()
    {
        let mut original = build_test_swf(codec);
        original[3] = 13;
        let source = dir.path().join(format!("original-{i}.swf"));
        std::fs::write(&source, &original)?;
        let mut editor = SwfEditor::new(SwfIndex::open(&source)?);
        let untouched = editor.clone();
        assert!(editor.replace(usize::MAX, &[]).is_err());
        assert!(editor.replace(0, &[]).is_err());
        assert!(editor.replace(5, &[0x96, 0xff, 0xff, 0]).is_err());
        assert!(editor.replace(5, &[0x99, 2, 0, 0xff, 0xff, 0]).is_err());
        assert!(editor.replace(5, &[0x06]).is_err());
        assert!(editor.replace(5, &[0x8d, 1, 0, 3, 0]).is_err());
        assert!(editor.replace(5, &[0, 0x06, 0]).is_err());
        editor.replace(5, &[0x06, 0])?;
        editor.replace(4, &[0xaa; 2048])?;
        editor.replace(4, &[0x42; 512])?;
        assert_eq!(editor.changes().collect::<Vec<_>>(), [4, 5]);
        assert_eq!(untouched.changes().len(), 0);
        assert_eq!(editor.original_item(4)?.as_ref(), b"test_binary_payload");
        assert_eq!(editor.item(4)?.as_ref(), &[0x42; 512]);
        assert_eq!(editor.scripts_at(5)?[0].data, &[6, 0]);
        assert!(editor.save_as(&source, CompressionKind::None).is_err());
        assert_eq!(std::fs::read(&source)?, original);
        for output in [
            CompressionKind::None,
            CompressionKind::Zlib,
            CompressionKind::Lzma,
        ] {
            let path = dir.path().join(format!("{i}-{}.swf", output.as_magic()));
            editor.save_as(&path, output)?;
            let bytes = std::fs::read(&path)?;
            let (saved, used) = SwfIndex::from_prefix(&bytes, 1 << 20)?;
            assert_eq!(used, bytes.len());
            assert_eq!(saved.header().compression, output);
            assert_eq!(saved.header().version, 13);
            assert_eq!(saved.raw_tag_payload(5), Some([6, 0].as_slice()));
            let Some(binary) = saved.raw_tag_payload(4) else {
                return Err("missing blob".into());
            };
            assert_eq!(&binary[..6], &[4, 0, 0, 0, 0, 0]);
            assert_eq!(&binary[6..], &[0x42; 512]);
            for tag in editor.movie().tags() {
                if !editor.changed(tag.index) {
                    assert_eq!(
                        saved.raw_tag_record(tag.index),
                        editor.movie().raw_tag_record(tag.index)
                    );
                }
            }
        }
        assert!(editor.revert(4));
        editor.replace(5, &[0x07, 0])?;
        assert_eq!(editor.changes().len(), 0);
        let restored = dir.path().join(format!("restored-{i}.swf"));
        editor.save_as(&restored, CompressionKind::None)?;
        assert_eq!(SwfIndex::open(restored)?.body(), editor.movie().body());
    }
    Ok(())
}

#[test]
fn edits_validate_images_and_shapes_and_retain_target_ids() -> Result<(), Box<dyn std::error::Error>>
{
    use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
    let mut editor = SwfEditor::new(SwfIndex::from_bytes(&build_test_swf(SwfCompression::None))?);
    assert!(editor.replace(1, &[1, 2, 3]).is_err());
    let Tag::DefineShape(mut shape) = editor.decode_tag(1)? else {
        return Err("missing shape".into());
    };
    for bitmap in [404, 2, u16::MAX] {
        shape.styles.fill_styles[0] = FillStyle::Bitmap {
            id: bitmap,
            is_smoothed: true,
            is_repeating: true,
            matrix: swf::Matrix::IDENTITY,
        };
        let mut bytes = Vec::new();
        swf::write::write_swf(
            &Header {
                version: 10,
                compression: SwfCompression::None,
                stage_size: Rectangle::default(),
                frame_rate: Fixed8::from_f32(12.),
                num_frames: 1,
            },
            &[Tag::DefineShape(shape.clone())],
            &mut bytes,
        )?;
        let donor = SwfIndex::from_bytes(&bytes)?;
        let imported = editor.replace(1, donor.raw_tag_payload(0).ok_or("donor shape")?);
        assert_eq!(imported.is_ok(), bitmap != 404, "bitmap {bitmap}");
    }
    editor.revert(1);
    assert!(editor.replace(2, b"not a bitmap").is_err());
    let mut png = Vec::new();
    PngEncoder::new(&mut png).write_image(
        &[255, 0, 0, 128, 12, 34, 56, 255],
        2,
        1,
        ExtendedColorType::Rgba8,
    )?;
    editor.replace(2, &png)?;
    assert_eq!(
        BitmapLibrary::for_editor(&editor).get(2)?.dimensions()?,
        (2, 1)
    );
    let mut donor = editor.original_item(1)?.into_owned();
    donor[0] = 42;
    let rgb = donor
        .windows(4)
        .position(|w| w == [255, 0, 0, 255])
        .ok_or("missing RGBA")?;
    donor[rgb..rgb + 3].copy_from_slice(&[0, 255, 0]);
    editor.replace(1, &donor)?;
    donor.push(0x11);
    assert!(editor.replace(1, &donor).is_err());
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("out.swf");
    assert!(editor.save_as(&path, CompressionKind::Lzma).is_err());
    assert!(!path.exists());
    editor.save_with_version(&path, CompressionKind::Lzma, 13)?;
    let movie = SwfIndex::open(&path)?;
    let image = BitmapLibrary::new(&movie).get(2)?.rgba()?;
    assert_eq!(image.as_raw(), &[255, 0, 0, 128, 12, 34, 56, 255]);
    let Tag::DefineShape(shape) = movie.decode_tag(1)? else {
        return Err("missing shape".into());
    };
    assert_eq!(shape.id, 1);
    assert_eq!(
        shape.styles.fill_styles,
        [FillStyle::Color(Color::from_rgb(0x00ff00, 255))]
    );
    Ok(())
}

#[test]
fn editing_abc_retains_names_and_other_bodies_across_u30_growth()
-> Result<(), Box<dyn std::error::Error>> {
    use swf::{DoAbc2, DoAbc2Flag, SwfStr};
    let mut abc = vec![16, 0, 46, 0, 0, 0, 0, 0, 0, 0, 0, 3];
    abc.extend([0; 15]);
    abc.push(3);
    for m in 0..3 {
        abc.extend([m, 2, 1, 0, 1, 3, 0x24, m, 0x48, 0, 0]);
    }
    let mut movie = Vec::new();
    let header = Header {
        version: 13,
        compression: SwfCompression::None,
        stage_size: Rectangle::default(),
        frame_rate: Fixed8::from_f32(12.),
        num_frames: 1,
    };
    swf::write::write_swf(
        &header,
        &[
            Tag::DoAbc2(DoAbc2 {
                name: SwfStr::from_bytes(b"code"),
                flags: DoAbc2Flag::from_bits_truncate(1),
                data: &abc,
            }),
            Tag::DoInitAction {
                id: 45,
                action_data: &[7, 0],
            },
            Tag::ShowFrame,
        ],
        &mut movie,
    )?;
    let mut editor = SwfEditor::new(SwfIndex::from_bytes(&movie)?);
    let mut code = vec![0x02; 128];
    code.extend([0x24, 9, 0x48]);
    assert!(editor.replace(0, &[1, 2, 3]).is_err());
    assert!(editor.replace_method(0, 99, &code).is_err());
    assert!(
        editor
            .replace_method(0, 0, &[0x10, 0xfd, 0xff, 0xff])
            .is_err()
    );
    assert!(editor.replace_method(0, 0, &[0xfe]).is_err());
    for invalid in [
        &[0x48][..],
        &[0x26, 0x26, 0x26, 0x48],
        &[0x26, 0x30, 0x26, 0x30, 0x47],
        &[0x1d, 0x47],
        &[0x2c, 1, 0x48],
        &[0x60, 0, 0x48],
        &[0xd0, 0x6c, 0, 0x48],
        &[0xd1, 0x48],
        &[0x10, 0, 0, 0],
        &[0x02],
        &[0x26, 0x11, 1, 0, 0, 0x26, 0x47],
    ] {
        assert!(
            editor.replace_method(0, 0, invalid).is_err(),
            "accepted {invalid:x?}"
        );
    }
    assert_eq!(editor.changes().len(), 0);
    editor.replace(0, &abc)?;
    let mut dynamic = abc.clone();
    dynamic.splice(10..11, [2, 0x11]); // RTQNameL #1
    editor.replace(0, &dynamic)?;
    for op in [0x60, 0x5f] {
        assert!(editor.replace_method(0, 0, &[op, 1, 0x48]).is_err());
    }
    for op in [0x80, 0x86, 0xb2] {
        assert!(editor.replace_method(0, 0, &[0x26, op, 1, 0x48]).is_err());
    }
    editor.replace_method(0, 0, &[0x26, 0x26, 0x5e, 1, 0x48])?;
    editor.replace(0, &abc)?;
    editor.replace_method(0, 0, &[0x47, 0x10, 0, 0, 0])?;
    editor.replace_method(0, 0, &code)?;
    editor.replace_method(0, 1, &[0x26, 0x48])?;
    editor.replace(1, &[6, 0])?;
    assert_eq!(editor.method_code(0, 0)?, code);
    assert_eq!(editor.scripts_at(0)?[0].data, editor.item(0)?.as_ref());
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("patched.swf");
    editor.save_as(&file, CompressionKind::Zlib)?;
    let saved = SwfEditor::new(SwfIndex::open(&file)?);
    assert_eq!(saved.method_code(0, 0)?, code);
    assert_eq!(saved.method_code(0, 1)?, &[0x26, 0x48]);
    assert_eq!(saved.method_code(0, 2)?, &[0x24, 2, 0x48]);
    assert_eq!(
        saved.movie().raw_tag_payload(1),
        Some([45, 0, 6, 0].as_slice())
    );
    let Tag::DoAbc2(script) = saved.movie().decode_tag(0)? else {
        return Err("missing ABC".into());
    };
    assert_eq!(script.name.as_bytes(), b"code");
    assert_eq!(script.flags.bits(), 1);
    assert_eq!(disassemble_abc(script.data, "code").error_count(), 0);
    Ok(())
}

#[test]
fn index_fws_cws_zws_and_lazy_decode() {
    for (swf_comp, expected_kind) in [
        (SwfCompression::None, CompressionKind::None),
        (SwfCompression::Zlib, CompressionKind::Zlib),
        (SwfCompression::Lzma, CompressionKind::Lzma),
    ] {
        let bytes = build_test_swf(swf_comp);
        let Ok(index) = SwfIndex::from_bytes(&bytes) else {
            panic!("failed to index {:?} SWF", swf_comp);
        };
        assert_eq!(index.header().compression, expected_kind);
        assert_eq!(index.header().version, 10);
        assert_eq!(index.header().avm_kind, AvmKind::Avm1);
        assert!(index.tags().len() >= 7);

        // On-demand decode of DefineShape (index 1)
        let Ok(Tag::DefineShape(shape)) = index.decode_tag(1) else {
            panic!("expected DefineShape at tag index 1");
        };
        let svg = shape_to_svg(&shape);
        assert!(svg.starts_with("<svg "));
        assert!(svg.contains("<path "));
        assert!(svg.trim_end().ends_with("</svg>"));
    }
}

#[test]
fn parallel_extract_all_asset_types() {
    let bytes = build_test_swf(SwfCompression::None);
    let Ok(index) = SwfIndex::from_bytes(&bytes) else {
        panic!("index failed");
    };
    let out_dir = std::env::temp_dir().join(format!("rffd_test_extract_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out_dir);

    let Ok(report) = extract_assets(&index, &out_dir, AssetFilter::all()) else {
        panic!("extract failed");
    };
    assert_eq!(report.shapes, 1);
    assert_eq!(report.images, 1);
    assert_eq!(report.sounds, 1);
    assert_eq!(report.binary, 1);
    assert_eq!(report.scripts, 1);
    assert!(report.errors.is_empty());

    // Verify generated PNG has valid PNG signature
    let mut found_png = false;
    if let Ok(entries) = std::fs::read_dir(out_dir.join("images")) {
        for entry in entries.flatten() {
            if let Ok(data) = std::fs::read(entry.path())
                && data.starts_with(b"\x89PNG\r\n\x1a\n")
            {
                found_png = true;
            }
        }
    }
    assert!(found_png, "lossless bitmap must export as a valid PNG");

    let _ = std::fs::remove_dir_all(&out_dir);
}

#[test]
fn avm2_per_method_fault_isolation() {
    // Minimal ABC with 3 methods:
    //   method 0: valid (getlocal_0, pushscope, returnvoid)
    //   method 1: malformed (getlocal_0, 0xFE invalid opcode)
    //   method 2: valid (pushbyte 7, returnvalue)
    let mut abc = Vec::new();
    abc.extend_from_slice(&16u16.to_le_bytes()); // minor
    abc.extend_from_slice(&46u16.to_le_bytes()); // major
    // empty constant pools (int, uint, double, string, ns, ns_set, mn)
    abc.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0]);
    // 3 method infos
    abc.push(3);
    for _ in 0..3 {
        abc.extend_from_slice(&[0, 0, 0, 0]); // params=0, ret=0, name=0, flags=0
    }
    // metadata=0, classes=0, scripts=0
    abc.extend_from_slice(&[0, 0, 0]);
    // 3 method bodies
    abc.push(3);
    let bodies: [&[u8]; 3] = [
        &[0xD0, 0x30, 0x47], // valid
        &[0xD0, 0xFE, 0x47], // invalid opcode 0xFE in middle
        &[0x24, 0x07, 0x48], // valid
    ];
    for (idx, code) in bodies.iter().enumerate() {
        abc.push(idx as u8); // method_idx
        abc.extend_from_slice(&[2, 1, 1, 2]); // stack/locals/scope
        abc.push(code.len() as u8);
        abc.extend_from_slice(code);
        abc.extend_from_slice(&[0, 0]); // exceptions=0, traits=0
    }

    let disasm = disassemble_abc(&abc, "fault_test");
    assert!(disasm.header_error.is_none());
    assert_eq!(disasm.methods.len(), 3);
    assert!(disasm.methods[0].error.is_none());
    assert_eq!(disasm.methods[0].instructions.len(), 3);

    assert!(disasm.methods[1].error.is_some());
    assert_eq!(disasm.methods[1].instructions.len(), 1); // decoded getlocal_0 before fault

    assert!(disasm.methods[2].error.is_none());
    assert_eq!(disasm.methods[2].instructions.len(), 2);

    let pcode = disasm.to_pcode_text();
    assert!(pcode.contains("[rffd-error] method #1 fault isolated:"));
    assert!(pcode.contains("returnvalue"));
}

#[test]
fn fuzz_malformed_inputs_never_panic() {
    let adversarial: Vec<Vec<u8>> = vec![
        vec![],
        b"FWS".to_vec(),
        b"BAD\x0a\x00\x00\x00\x00".to_vec(),
        b"FWS\x0a\xff\xff\xff\xff".to_vec(),
        b"CWS\x0a\x10\x00\x00\x00not_zlib_data".to_vec(),
        b"ZWS\x0a\x10\x00\x00\x00\x01\x02\x03".to_vec(),
        // Huge declared uncompressed size (zip bomb attempt)
        b"CWS\x0a\xff\xff\xff\x7f\x78\x9c\x03\x00\x00\x00\x00\x01".to_vec(),
        // Valid outer header + truncated RECT + huge tag length
        vec![
            b'F', b'W', b'S', 10, 32, 0, 0, 0, 0x00, 0x00, 0x18, 0x01, 0x00, 0xFF, 0xFF, 0xFF,
            0xFF, 0xFF, 0x7F,
        ],
    ];

    for input in &adversarial {
        let _ = SwfIndex::from_bytes(input);
        let _ = disassemble_abc(input, "fuzz");
        let _ = disassemble_avm1(input, 10, "fuzz");
    }

    // Deterministic pseudo-random fuzz sweep across 256 mutated payloads
    let mut state: u64 = 0x5EED_CAFE_BABE_1234;
    for len in 0..256usize {
        let mut buf = Vec::with_capacity(len);
        for _ in 0..len {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            buf.push((state >> 56) as u8);
        }
        let _ = SwfIndex::from_bytes(&buf);
        let _ = disassemble_abc(&buf, "prng_fuzz");
        let _ = disassemble_avm1(&buf, 9, "prng_fuzz");
    }
}

#[test]
fn movie_prefix_respects_encoded_boundaries_and_size_budget() -> Result<(), rffd_core::RffdError> {
    for kind in [
        SwfCompression::None,
        SwfCompression::Zlib,
        SwfCompression::Lzma,
    ] {
        let movie = build_test_swf(kind);
        let mut joined = movie.clone();
        joined.extend_from_slice(&movie);
        let (index, consumed) = SwfIndex::from_prefix(&joined, 1024 * 1024)?;
        assert_eq!(consumed, movie.len());
        assert_eq!(index.header().file_size, consumed as u64);
        assert!(SwfIndex::from_prefix(&joined, 64).is_err());
        assert!(SwfIndex::from_prefix(&movie[..movie.len() - 1], 1024 * 1024).is_err());
    }
    Ok(())
}

#[test]
fn nested_sprites_are_bounded_before_decode() -> Result<(), rffd_core::RffdError> {
    let mut record = vec![0, 0];
    for _ in 0..128 {
        let mut parent = ((39u16 << 6) | 63).to_le_bytes().to_vec();
        parent.extend_from_slice(&(record.len() as u32 + 6).to_le_bytes());
        parent.extend_from_slice(&[1, 0, 1, 0]);
        parent.extend_from_slice(&record);
        parent.extend_from_slice(&[0, 0]);
        record = parent;
    }
    let mut bytes = b"FWS\x0a\x00\x00\x00\x00\x00\x00\x18\x01\x00".to_vec();
    bytes.extend_from_slice(&record);
    bytes.extend_from_slice(&[0, 3, 0, 0]); // empty DoAction, End
    let size = bytes.len() as u32;
    bytes[4..8].copy_from_slice(&size.to_le_bytes());
    let index = SwfIndex::from_bytes(&bytes)?;
    assert!(index.decode_tag(0).is_err());
    assert!(matches!(index.decode_tag(1), Ok(Tag::DoAction(_))));
    Ok(())
}

#[test]
fn long_function_names_do_not_multiply_into_child_labels() {
    let mut header = vec![b'a'; 4096];
    header.extend_from_slice(&[0, 0, 0, 1, 0]);
    let mut bytes = vec![0x9b];
    bytes.extend_from_slice(&(header.len() as u16).to_le_bytes());
    bytes.extend_from_slice(&header);
    bytes.extend_from_slice(&[0, 0]);
    let disasm = disassemble_avm1(&bytes, 8, "root");
    assert_eq!(disasm.blocks.len(), 2);
    assert!(disasm.blocks[1].name.len() <= 256);
    assert!(disasm.blocks[0].instructions[0].operands.len() > 4096);
}
