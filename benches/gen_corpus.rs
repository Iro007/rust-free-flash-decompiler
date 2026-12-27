use flate2::Compression;
use flate2::write::{GzEncoder, ZlibEncoder};
use serde_json::json;
use std::env;
use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use swf::{
    AudioCompression, BitmapFormat, Color, Compression as SwfCompression, DefineBinaryData,
    DefineBitsLossless, DoAbc2, DoAbc2Flag, FileAttributes, FillStyle, Fixed8, Header, LineStyle,
    Point, PointDelta, Rectangle, Shape, ShapeFlag, ShapeRecord, ShapeStyles, Sound, SoundFormat,
    StyleChangeData, SwfStr, Tag, Twips,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out_dir = env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("benches/corpus"));
    fs::create_dir_all(&out_dir)?;

    let f1 = out_dir.join("01_small_avm1.swf");
    let f2 = out_dir.join("02_medium_avm2.swf");
    let f3 = out_dir.join("03_large_multi_asset.swf");
    let f4 = out_dir.join("04_nested_packed.swf");
    let f5 = out_dir.join("05_timeline_cws.swf");
    let f6 = out_dir.join("06_classes_zws.swf");
    let f7 = out_dir.join("07_binary_112m.swf");
    let f8 = out_dir.join("08_layers.swf");
    let f9 = out_dir.join("09_bundle.bin");
    let f10 = out_dir.join("10_bundle.zip");
    let f11 = out_dir.join("11_mixed.bin");

    write_small_avm1(&f1)?;
    write_classes(&f2, 24, 4, SwfCompression::Zlib)?;
    write_large_multi_asset(&f3)?;
    write_nested_packed(&f4)?;

    write_timeline(&f5)?;
    write_classes(&f6, 160, 10, SwfCompression::Lzma)?;
    write_binary_stress(&f7)?;
    write_layers(&f8, &fs::read(&f4)?, &fs::read(&f5)?, &fs::read(&f6)?)?;
    let mut bundle = b"RFFD".to_vec();
    let mut zip = zip::ZipWriter::new(File::create(&f10)?);
    let mut members = Vec::new();
    for path in [&f1, &f2, &f6] {
        let name = path
            .file_name()
            .ok_or("missing filename")?
            .to_string_lossy();
        let data = fs::read(path)?;
        members.push(name.to_string());
        zip.start_file(
            name,
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated),
        )?;
        zip.write_all(&data)?;
        bundle.extend(&data);
        if path == &f2 {
            fs::write(&f9, &bundle)?;
        }
    }
    zip.finish()?;
    fs::write(&f11, &bundle)?;

    // Independent output expectations. `binary` pairs the tag index and
    // character ID; `abc` gives the tag index and methods per class.
    let mut inventory = serde_json::Map::new();
    for (p, expected) in [
        (
            &f1,
            json!({"tags":8, "assets":{"svg":3}, "scripts":1, "units":1, "timeline":true, "methods":2}),
        ),
        (
            &f2,
            json!({"tags":6, "assets":{"svg":1}, "scripts":1, "units":24, "abc":[3,4]}),
        ),
        (
            &f3,
            json!({"tags":257, "assets":{"svg":200,"png":32,"wav":8,"bin":12}, "scripts":1, "units":10, "abc":[254,4], "binary":[242,241]}),
        ),
        (
            &f4,
            json!({"tags":6, "assets":{"svg":1,"bin":1}, "scripts":1, "units":2, "abc":[3,2], "binary":[2,2], "movies":1, "occurrences":1}),
        ),
        (
            &f5,
            json!({"tags":257, "assets":{}, "scripts":128, "units":128, "timeline":true, "methods":128}),
        ),
        (
            &f6,
            json!({"tags":6, "assets":{"svg":1}, "scripts":1, "units":160, "abc":[3,10]}),
        ),
        (
            &f7,
            json!({"tags":17, "assets":{"bin":14}, "scripts":0, "units":0, "binary":[1,1]}),
        ),
        (
            &f8,
            json!({"tags":6, "assets":{"bin":3}, "scripts":0, "units":0, "binary":[1,1], "movies":4, "occurrences":6}),
        ),
        (&f9, json!({"bundle":members[..2]})),
        (&f10, json!({"bundle":members})),
        (&f11, json!({"bundle":members})),
    ] {
        let meta = fs::metadata(p)?;
        println!("Generated {:<42} {:>10} bytes", p.display(), meta.len());
        inventory.insert(
            p.file_name()
                .ok_or("missing filename")?
                .to_string_lossy()
                .into_owned(),
            expected,
        );
    }
    fs::write(
        out_dir.join("inventory.json"),
        serde_json::to_vec_pretty(&inventory)?,
    )?;

    Ok(())
}

fn default_header(version: u8, compression: SwfCompression) -> Header {
    Header {
        compression,
        version,
        stage_size: Rectangle {
            x_min: Twips::ZERO,
            x_max: Twips::from_pixels(800.0),
            y_min: Twips::ZERO,
            y_max: Twips::from_pixels(600.0),
        },
        frame_rate: Fixed8::from_f32(30.0),
        num_frames: 1,
    }
}

fn make_rect_shape(id: u16, x: f64, y: f64, w: f64, h: f64, color: Color) -> Box<Shape> {
    let x0 = Twips::from_pixels(x);
    let y0 = Twips::from_pixels(y);
    let x1 = Twips::from_pixels(x + w);
    let y1 = Twips::from_pixels(y + h);
    let dx = Twips::from_pixels(w);
    let dy = Twips::from_pixels(h);

    Box::new(Shape {
        version: 3,
        id,
        shape_bounds: Rectangle {
            x_min: x0,
            x_max: x1,
            y_min: y0,
            y_max: y1,
        },
        edge_bounds: Rectangle {
            x_min: x0,
            x_max: x1,
            y_min: y0,
            y_max: y1,
        },
        flags: ShapeFlag::empty(),
        styles: ShapeStyles {
            fill_styles: vec![FillStyle::Color(color)],
            line_styles: vec![
                LineStyle::new()
                    .with_width(Twips::from_pixels(2.0))
                    .with_color(Color::BLACK),
            ],
        },
        shape: vec![
            ShapeRecord::StyleChange(Box::new(StyleChangeData {
                move_to: Some(Point::new(x0, y0)),
                fill_style_0: Some(1),
                fill_style_1: None,
                line_style: Some(1),
                new_styles: None,
            })),
            ShapeRecord::StraightEdge {
                delta: PointDelta::new(dx, Twips::ZERO),
            },
            ShapeRecord::StraightEdge {
                delta: PointDelta::new(Twips::ZERO, dy),
            },
            ShapeRecord::StraightEdge {
                delta: PointDelta::new(-dx, Twips::ZERO),
            },
            ShapeRecord::StraightEdge {
                delta: PointDelta::new(Twips::ZERO, -dy),
            },
        ],
    })
}

fn make_avm1_script() -> Vec<u8> {
    // Valid AVM1 bytecode:
    // Push "counter", Push 42, SetVariable, Push "hello_rffd", Trace,
    // DefineFunction "compute"(a, b) { Push 10, Push 20, Add2, Return }, End
    let mut actions = Vec::new();
    // ActionPush (0x96): string "counter" + int32 42
    let mut push_payload = Vec::new();
    push_payload.push(0x00); // String
    push_payload.extend_from_slice(b"counter\0");
    push_payload.push(0x07); // Integer
    push_payload.extend_from_slice(&42i32.to_le_bytes());
    actions.push(0x96);
    actions.extend_from_slice(&(push_payload.len() as u16).to_le_bytes());
    actions.extend_from_slice(&push_payload);
    // SetVariable (0x1D)
    actions.push(0x1D);

    // Push "hello_rffd" + Trace (0x26)
    let mut push_str = Vec::new();
    push_str.push(0x00);
    push_str.extend_from_slice(b"hello_rffd\0");
    actions.push(0x96);
    actions.extend_from_slice(&(push_str.len() as u16).to_le_bytes());
    actions.extend_from_slice(&push_str);
    actions.push(0x26);

    // DefineFunction (0x9B) "compute"(a, b)
    let mut fn_body = Vec::new();
    let mut fn_push = Vec::new();
    fn_push.push(0x07);
    fn_push.extend_from_slice(&10i32.to_le_bytes());
    fn_push.push(0x07);
    fn_push.extend_from_slice(&20i32.to_le_bytes());
    fn_body.push(0x96);
    fn_body.extend_from_slice(&(fn_push.len() as u16).to_le_bytes());
    fn_body.extend_from_slice(&fn_push);
    fn_body.push(0x47); // Add2
    fn_body.push(0x3E); // Return

    let mut fn_header = Vec::new();
    fn_header.extend_from_slice(b"compute\0");
    fn_header.extend_from_slice(&2u16.to_le_bytes()); // num_params
    fn_header.extend_from_slice(b"a\0");
    fn_header.extend_from_slice(b"b\0");
    fn_header.extend_from_slice(&(fn_body.len() as u16).to_le_bytes());

    actions.push(0x9B);
    actions.extend_from_slice(&(fn_header.len() as u16).to_le_bytes());
    actions.extend_from_slice(&fn_header);
    actions.extend_from_slice(&fn_body);

    // End (0x00)
    actions.push(0x00);
    actions
}

fn write_u30(out: &mut Vec<u8>, mut val: u32) {
    loop {
        let mut byte = (val & 0x7f) as u8;
        val >>= 7;
        if val != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if val == 0 {
            break;
        }
    }
}

/// Build a spec-compliant AVM2 ABC binary with `num_classes` classes, each having
/// `methods_per_class` methods + instance init + class init + script init.
fn build_valid_abc(num_classes: usize, methods_per_class: usize) -> Vec<u8> {
    let mut abc = Vec::new();
    // minor=16, major=46
    abc.extend_from_slice(&16u16.to_le_bytes());
    abc.extend_from_slice(&46u16.to_le_bytes());

    // Constant pool:
    // ints: [0, 7, 13, 42]
    write_u30(&mut abc, 4);
    write_u30(&mut abc, 7);
    write_u30(&mut abc, 13);
    write_u30(&mut abc, 42);
    // uints: empty
    write_u30(&mut abc, 0);
    // doubles: empty
    write_u30(&mut abc, 0);

    // strings:
    // 1: "" (empty package)
    // 2: "Object"
    // 3: "bench"
    // 4..4+num_classes: "BenchClass0" ..
    // next methods_per_class: "compute0" ..
    let mut strings: Vec<String> = vec![String::new(), "Object".to_string(), "bench".to_string()];
    let class_str_start = strings.len() + 1; // 1-based ABC index
    for c in 0..num_classes {
        strings.push(format!("BenchClass{c}"));
    }
    let method_str_start = strings.len() + 1;
    for m in 0..methods_per_class {
        strings.push(format!("compute{m}"));
    }

    write_u30(&mut abc, (strings.len() + 1) as u32);
    for s in &strings {
        write_u30(&mut abc, s.len() as u32);
        abc.extend_from_slice(s.as_bytes());
    }

    // namespaces:
    // 1: PackageNamespace("") -> string 1
    // 2: PackageNamespace("bench") -> string 3
    write_u30(&mut abc, 3);
    abc.push(0x16); // CONSTANT_PackageNamespace
    write_u30(&mut abc, 1);
    abc.push(0x16);
    write_u30(&mut abc, 3);

    // ns_sets: empty
    write_u30(&mut abc, 0);

    // multinames:
    // 1: QName(ns=1, name=2) -> Object
    // 2..2+num_classes: QName(ns=2, name=class_str_start+c) -> bench::BenchClass{c}
    // next methods_per_class: QName(ns=1, name=method_str_start+m) -> compute{m}
    let total_mns = 1 + num_classes + methods_per_class;
    write_u30(&mut abc, (total_mns + 1) as u32);
    // mn 1: Object
    abc.push(0x07);
    write_u30(&mut abc, 1);
    write_u30(&mut abc, 2);
    // mn 2..: classes
    let class_mn_start = 2usize;
    for c in 0..num_classes {
        abc.push(0x07);
        write_u30(&mut abc, 2);
        write_u30(&mut abc, (class_str_start + c) as u32);
    }
    // mn ..: method names
    let method_mn_start = class_mn_start + num_classes;
    for m in 0..methods_per_class {
        abc.push(0x07);
        write_u30(&mut abc, 1);
        write_u30(&mut abc, (method_str_start + m) as u32);
    }

    // Methods layout:
    // For each class c:
    //   base = c * (methods_per_class + 2)
    //   base + 0: iinit
    //   base + 1: cinit
    //   base + 2 + m: compute{m}
    // Then one script initializer per class.
    let per_class_methods = methods_per_class + 2;
    let script_init_idx = num_classes * per_class_methods;
    let total_methods = script_init_idx + num_classes;

    write_u30(&mut abc, total_methods as u32);
    for c in 0..num_classes {
        // iinit
        write_u30(&mut abc, 0); // param_count
        write_u30(&mut abc, 0); // return_type (*)
        write_u30(&mut abc, (class_str_start + c) as u32); // name
        abc.push(0); // flags
        // cinit
        write_u30(&mut abc, 0);
        write_u30(&mut abc, 0);
        write_u30(&mut abc, 0);
        abc.push(0);
        // compute{m}
        for m in 0..methods_per_class {
            write_u30(&mut abc, 0);
            write_u30(&mut abc, 0);
            write_u30(&mut abc, (method_str_start + m) as u32);
            abc.push(0);
        }
    }
    for _ in 0..num_classes {
        abc.extend([0; 4]);
    }

    // Metadata: 0
    write_u30(&mut abc, 0);

    // Instances
    write_u30(&mut abc, num_classes as u32);
    for c in 0..num_classes {
        let base = c * per_class_methods;
        write_u30(&mut abc, (class_mn_start + c) as u32); // name
        write_u30(&mut abc, 1); // super_name = Object
        abc.push(0); // flags
        write_u30(&mut abc, 0); // interface_count
        write_u30(&mut abc, base as u32); // iinit
        // traits: methods_per_class Method traits
        write_u30(&mut abc, methods_per_class as u32);
        for m in 0..methods_per_class {
            write_u30(&mut abc, (method_mn_start + m) as u32); // trait name
            abc.push(0x01); // Trait_Method
            write_u30(&mut abc, 0); // disp_id
            write_u30(&mut abc, (base + 2 + m) as u32); // method idx
        }
    }

    // Classes
    for c in 0..num_classes {
        let base = c * per_class_methods;
        write_u30(&mut abc, (base + 1) as u32); // cinit
        write_u30(&mut abc, 0); // traits
    }

    write_u30(&mut abc, num_classes as u32);
    for c in 0..num_classes {
        write_u30(&mut abc, (script_init_idx + c) as u32);
        write_u30(&mut abc, 1);
        write_u30(&mut abc, (class_mn_start + c) as u32);
        abc.push(0x04); // Trait_Class
        write_u30(&mut abc, 1); // slot_id
        write_u30(&mut abc, c as u32); // classi
    }

    // Method bodies
    write_u30(&mut abc, total_methods as u32);
    for c in 0..num_classes {
        let base = c * per_class_methods;
        // iinit: getlocal_0, pushscope, getlocal_0, constructsuper 0, returnvoid
        let iinit_code = [0xD0, 0x30, 0xD0, 0x49, 0x00, 0x47];
        write_method_body(&mut abc, base, 2, 1, 3, 4, &iinit_code);

        // cinit: getlocal_0, pushscope, returnvoid
        let cinit_code = [0xD0, 0x30, 0x47];
        write_method_body(&mut abc, base + 1, 1, 1, 2, 3, &cinit_code);

        // compute{m}: getlocal_0, pushscope, pushbyte (m+1), pushint 1, add, pushint 2, multiply, returnvalue
        for m in 0..methods_per_class {
            let code = [
                0xD0,
                0x30,
                0x24,
                ((m % 100) + 1) as u8,
                0x2D,
                1,
                0xA0,
                0x2D,
                2,
                0xA2,
                0x48,
            ];
            write_method_body(&mut abc, base + 2 + m, 4, 2, 3, 4, &code);
        }
    }

    for c in 0..num_classes {
        // Install the class on the global object, with Object as its base.
        let mut code = vec![0xd0, 0x30, 0x65, 0, 0x60, 1, 0x30, 0x60, 1, 0x58];
        write_u30(&mut code, c as u32);
        code.extend([0x1d, 0x68]);
        write_u30(&mut code, (class_mn_start + c) as u32);
        code.push(0x47);
        write_method_body(&mut abc, script_init_idx + c, 2, 1, 0, 2, &code);
    }

    abc
}

fn write_method_body(
    abc: &mut Vec<u8>,
    method_idx: usize,
    max_stack: u32,
    local_count: u32,
    init_scope: u32,
    max_scope: u32,
    code: &[u8],
) {
    write_u30(abc, method_idx as u32);
    write_u30(abc, max_stack);
    write_u30(abc, local_count);
    write_u30(abc, init_scope);
    write_u30(abc, max_scope);
    write_u30(abc, code.len() as u32);
    abc.extend_from_slice(code);
    write_u30(abc, 0); // exception_count
    write_u30(abc, 0); // trait_count
}

fn end_timeline(actions: &mut Vec<u8>) {
    // A trace sentinel lets the test player stop at the end of one pass.
    actions.pop();
    actions.extend(b"\x96\x0b\x00\x00rffd:done\x00\x26\x07\x00");
}

fn write_small_avm1(path: &PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    let mut actions = make_avm1_script();
    end_timeline(&mut actions);
    let s1 = make_rect_shape(1, 20.0, 20.0, 120.0, 80.0, Color::from_rgb(0xE04030, 255));
    let s2 = make_rect_shape(2, 180.0, 40.0, 150.0, 100.0, Color::from_rgb(0x3080E0, 255));
    let s3 = make_rect_shape(3, 360.0, 60.0, 90.0, 90.0, Color::from_rgb(0x40C060, 255));

    let tags = vec![
        Tag::FileAttributes(FileAttributes::empty()),
        Tag::SetBackgroundColor(Color::WHITE),
        Tag::DefineShape(s1),
        Tag::DefineShape(s2),
        Tag::DefineShape(s3),
        Tag::DoAction(&actions),
        Tag::ShowFrame,
    ];
    let header = default_header(8, SwfCompression::None);
    let mut file = File::create(path)?;
    swf::write::write_swf(&header, &tags, &mut file)?;
    Ok(())
}

fn write_classes(
    path: &PathBuf,
    classes: usize,
    methods: usize,
    compression: SwfCompression,
) -> Result<(), Box<dyn std::error::Error>> {
    let abc = build_valid_abc(classes, methods);
    let s1 = make_rect_shape(1, 10.0, 10.0, 200.0, 150.0, Color::from_rgb(0x2060A0, 255));
    let tags = vec![
        Tag::FileAttributes(FileAttributes::IS_ACTION_SCRIPT_3),
        Tag::SetBackgroundColor(Color::from_rgb(0x101820, 255)),
        Tag::DefineShape(s1),
        Tag::DoAbc2(DoAbc2 {
            flags: DoAbc2Flag::LAZY_INITIALIZE,
            name: SwfStr::from_utf8_str("bench/Main"),
            data: &abc,
        }),
        Tag::ShowFrame,
    ];
    let header = default_header(14, compression);
    let mut file = File::create(path)?;
    swf::write::write_swf(&header, &tags, &mut file)?;
    Ok(())
}

fn make_lossless_zlib(width: u16, height: u16, seed: u8) -> Result<Vec<u8>, std::io::Error> {
    let mut pixels = Vec::with_capacity(usize::from(width) * usize::from(height) * 4);
    for y in 0..height {
        for x in 0..width {
            pixels.push(255); // A
            pixels.push(((x.wrapping_mul(3) ^ y) as u8).wrapping_add(seed)); // R
            pixels.push(((y.wrapping_mul(5) ^ x) as u8).wrapping_add(seed.wrapping_mul(2))); // G
            pixels.push(((x.wrapping_add(y)) as u8).wrapping_add(seed.wrapping_mul(3))); // B
        }
    }
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(&pixels)?;
    encoder.finish()
}

fn write_large_multi_asset(path: &PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    let abc = build_valid_abc(10, 4);

    // Pre-build owned buffers so Tag borrows live until write_swf completes.
    let mut image_buffers = Vec::with_capacity(32);
    for i in 0..32u8 {
        image_buffers.push(make_lossless_zlib(128, 128, i)?);
    }

    let mut sound_buffers = Vec::with_capacity(8);
    for i in 0..8u8 {
        // 8192 samples * 2 bytes = 16 KB PCM per sound
        let mut pcm = Vec::with_capacity(16384);
        for s in 0..8192u16 {
            let sample = ((s.wrapping_mul(17 + u16::from(i))) as i16).wrapping_mul(13);
            pcm.extend_from_slice(&sample.to_le_bytes());
        }
        sound_buffers.push(pcm);
    }

    let mut bin_buffers = Vec::with_capacity(12);
    for i in 0..12u8 {
        // 1 MiB deterministic binary payload per tag -> 12 MiB total (>10 MB SWF)
        let mut blob = vec![0u8; 1024 * 1024];
        for (idx, b) in blob.iter_mut().enumerate() {
            *b = ((idx as u8).wrapping_mul(31)).wrapping_add(i);
        }
        bin_buffers.push(blob);
    }

    let mut tags: Vec<Tag<'_>> = Vec::with_capacity(300);
    tags.push(Tag::FileAttributes(FileAttributes::IS_ACTION_SCRIPT_3));
    tags.push(Tag::SetBackgroundColor(Color::WHITE));

    let mut next_id = 1u16;
    for i in 0..200u16 {
        let x = f64::from((i % 20) * 35);
        let y = f64::from((i / 20) * 45);
        let color = Color::from_rgb((u32::from(i) * 0x01070D) & 0x00FF_FFFF, 255);
        tags.push(Tag::DefineShape(make_rect_shape(
            next_id, x, y, 30.0, 30.0, color,
        )));
        next_id += 1;
    }

    for buf in &image_buffers {
        tags.push(Tag::DefineBitsLossless(DefineBitsLossless {
            version: 2,
            id: next_id,
            format: BitmapFormat::Rgb32,
            width: 128,
            height: 128,
            data: std::borrow::Cow::Borrowed(buf.as_slice()),
        }));
        next_id += 1;
    }

    for pcm in &sound_buffers {
        tags.push(Tag::DefineSound(Sound {
            id: next_id,
            format: SoundFormat {
                compression: AudioCompression::Uncompressed,
                sample_rate: 11025,
                is_stereo: false,
                is_16_bit: true,
            },
            num_samples: 8192,
            data: pcm.as_slice(),
        }));
        next_id += 1;
    }

    for blob in &bin_buffers {
        tags.push(Tag::DefineBinaryData(DefineBinaryData {
            id: next_id,
            data: blob.as_slice(),
        }));
        next_id += 1;
    }

    tags.push(Tag::DoAbc2(DoAbc2 {
        flags: DoAbc2Flag::LAZY_INITIALIZE,
        name: SwfStr::from_utf8_str("bench/LargeAssets"),
        data: &abc,
    }));
    tags.push(Tag::ShowFrame);

    let header = default_header(10, SwfCompression::None);
    let mut file = File::create(path)?;
    swf::write::write_swf(&header, &tags, &mut file)?;
    Ok(())
}

fn write_nested_packed(path: &PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    // Build an inner SWF in memory
    let inner_actions = make_avm1_script();
    let inner_shape = make_rect_shape(1, 0.0, 0.0, 100.0, 100.0, Color::from_rgb(0xFF9900, 255));
    let inner_tags = vec![
        Tag::FileAttributes(FileAttributes::empty()),
        Tag::DefineShape(inner_shape),
        Tag::DoAction(&inner_actions),
        Tag::ShowFrame,
    ];
    let inner_header = default_header(9, SwfCompression::None);
    let mut inner_bytes = Vec::new();
    swf::write::write_swf(&inner_header, &inner_tags, &mut inner_bytes)?;

    // Wrap the inner SWF inside an outer SWF's DefineBinaryData tag
    let outer_abc = build_valid_abc(2, 2);
    let outer_shape = make_rect_shape(1, 5.0, 5.0, 50.0, 50.0, Color::from_rgb(0x3366CC, 255));
    let outer_tags = vec![
        Tag::FileAttributes(FileAttributes::IS_ACTION_SCRIPT_3),
        Tag::DefineShape(outer_shape),
        Tag::DefineBinaryData(DefineBinaryData {
            id: 2,
            data: &inner_bytes,
        }),
        Tag::DoAbc2(DoAbc2 {
            flags: DoAbc2Flag::LAZY_INITIALIZE,
            name: SwfStr::from_utf8_str("loader/OuterWrapper"),
            data: &outer_abc,
        }),
        Tag::ShowFrame,
    ];
    let outer_header = default_header(10, SwfCompression::None);
    let mut file = File::create(path)?;
    swf::write::write_swf(&outer_header, &outer_tags, &mut file)?;
    Ok(())
}

fn write_timeline(path: &PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    let mut header = default_header(7, SwfCompression::Zlib);
    header.num_frames = 128;
    let frames: Vec<_> = (0..header.num_frames)
        .map(|frame| {
            // Push a frame number, multiply by two, and trace the result.
            let mut actions = vec![0x96, 10, 0, 7];
            actions.extend(i32::from(frame).to_le_bytes());
            actions.extend([7, 2, 0, 0, 0, 0x0c, 0x26, 0]);
            if frame + 1 == header.num_frames {
                end_timeline(&mut actions);
            }
            actions
        })
        .collect();
    let tags: Vec<_> = frames
        .iter()
        .flat_map(|frame| [Tag::DoAction(frame), Tag::ShowFrame])
        .collect();
    swf::write::write_swf(&header, &tags, File::create(path)?)?;
    Ok(())
}

fn write_binary_stress(path: &PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    let header = default_header(10, SwfCompression::None);
    let mut tags = vec![Tag::FileAttributes(FileAttributes::empty())];
    let blocks: Vec<_> = (0..14u8).map(|n| vec![0xa0 + n; 8 << 20]).collect();
    for (index, data) in blocks.iter().enumerate() {
        tags.push(Tag::DefineBinaryData(DefineBinaryData {
            id: index as u16 + 1,
            data,
        }));
    }
    tags.push(Tag::ShowFrame);
    swf::write::write_swf(&header, &tags, File::create(path)?)?;
    Ok(())
}

fn write_layers(
    path: &PathBuf,
    parent: &[u8],
    timeline: &[u8],
    classes: &[u8],
) -> Result<(), Box<dyn std::error::Error>> {
    let mut zlib = ZlibEncoder::new(Vec::new(), Compression::default());
    zlib.write_all(parent)?;
    let zlib = zlib.finish()?;
    let mut gzip = Vec::new();
    for part in timeline.chunks(timeline.len().div_ceil(3)) {
        let mut member = GzEncoder::new(&mut gzip, Compression::default());
        member.write_all(part)?;
        member.finish()?;
    }
    gzip.extend(classes);
    let raw = [b"movie:".as_slice(), timeline, classes].concat();
    let tags = [
        Tag::FileAttributes(FileAttributes::empty()),
        Tag::DefineBinaryData(DefineBinaryData { id: 1, data: &zlib }),
        Tag::DefineBinaryData(DefineBinaryData { id: 2, data: &gzip }),
        Tag::DefineBinaryData(DefineBinaryData { id: 3, data: &raw }),
        Tag::ShowFrame,
    ];
    swf::write::write_swf(
        &default_header(14, SwfCompression::Zlib),
        &tags,
        File::create(path)?,
    )?;
    Ok(())
}
