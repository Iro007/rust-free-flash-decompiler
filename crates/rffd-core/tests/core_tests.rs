use flate2::Compression;
use flate2::write::ZlibEncoder;
use rffd_core::{
    AssetFilter, AvmKind, CompressionKind, SwfIndex, disassemble_abc, disassemble_avm1,
    extract_assets, shape_to_svg,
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
