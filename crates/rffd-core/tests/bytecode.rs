use rffd_core::{
    SwfIndex, Vm,
    abc::{Abc, Multiname, TraitKind},
    avm1::action_blocks,
    disassemble_abc, disassemble_avm1,
    opcode::{Code, decode},
};
use swf::{Header, Sprite, Tag, avm1::types::Action};

#[test]
fn abc_preserves_signatures_traits_metadata_code_and_exceptions() -> Result<(), String> {
    let mut bytes = vec![16, 0, 46, 0, 0, 0, 0, 9];
    for s in [
        "fixture", "Main", "int", "value", "result", "label", "key", "hello",
    ] {
        bytes.push(s.len() as u8);
        bytes.extend_from_slice(s.as_bytes());
    }
    bytes.extend_from_slice(&[
        3, 0x16, 1, 0x16, 0, 0, // namespace table and empty namespace sets
        5, 7, 1, 2, 7, 2, 3, 7, 2, 5, 0x1d, 1, 1, 2, 2, 1, 2, 2, 5, 0x88, 1, 0, 10, 4, 0, 0, 0, 0,
        1, 6, 1, 7, 8, // metadata
        1, 1, 0, 3, 0, 1, 1, 3, 0x61, 0, 0, 1, 0, 1, 0, 1, 1, 1, 1, 4, 1,
        0, // class and script
        1, 0, 1, 2, 1, 2, 4, 0xd1, 0x48, 0x29, 0x47, 1, 0, 2, 2, 2, 3,
        0, // exception and traits
    ]);
    let abc = Abc::parse(&bytes)?;
    assert_eq!(abc.pool.name(4)?, "fixture::Main.<int>");
    assert!(matches!(abc.pool.names[4], Multiname::Generic { .. }));
    assert_eq!(abc.metadata[0].items, [(7, 8)]);
    let sig = &abc.signatures[0];
    assert_eq!(sig.param_names, [4]);
    assert_eq!(sig.param_types, [2]);
    assert_eq!(abc.pool.literal(sig.optional[0])?, "false");
    let member = &abc.classes[0].instance.traits[0];
    assert!(matches!(member.kind, TraitKind::Method { index: 0, .. }));
    assert!(member.is_override);
    assert_eq!(member.metadata, [0]);
    let body = abc.body(0).ok_or("no body")?;
    assert_eq!(body.exceptions[0].target, 2);
    assert_eq!(body.code, &bytes[body.code_offset..body.code_offset + 4]);
    assert_eq!(bytes[body.length_offset], 4);
    assert_eq!(decode(body.code).next().ok_or("missing")??.a, 1);
    for n in 0..bytes.len() {
        assert!(Abc::parse(&bytes[..n]).is_err());
    }
    Ok(())
}

#[test]
fn decoder_preserves_byte_offsets_immediates_and_switch_bases() -> Result<(), String> {
    let bytes = [
        0x25, 0xff, 0xff, 3, 0x11, 0xf8, 0xff, 0xff, 0x1b, 11, 0, 0, 1, 0, 0, 0, 0xf8, 0xff, 0xff,
        0x47,
    ];
    let ops = decode(&bytes).collect::<Result<Vec<_>, _>>()?;
    assert_eq!(ops[0].a as i32, -1);
    assert_eq!(ops[1].target(), Some(0));
    assert_eq!(ops[2].code, Code::LookupSwitch);
    assert_eq!(&*ops[2].cases, &[0, -8]);
    assert_eq!(ops[2].target(), Some(ops[3].offset));
    for bytes in [
        &[0x1b, 0, 0, 0, 255, 255, 255, 127][..],
        &[0x46, 1],
        &[0x4b],
        &[0x4d],
    ] {
        assert!(decode(bytes).next().ok_or("no op")?.is_err());
    }
    Ok(())
}

#[test]
fn avm1_retains_parents_registers_and_constant_pool() -> Result<(), String> {
    let bytes = [
        0x88, 4, 0, 1, 0, b'x', 0, 0x8e, 12, 0, b'f', 0, 1, 0, 2, 1, 0, 2, b'n', 0, 6, 0, 0x96, 2,
        0, 8, 0, 0x3e, 0,
    ];
    let blocks = action_blocks(&bytes, 8, "test");
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0].ops[1].children, 1..2);
    assert_eq!(blocks[1].pool, Some((0, 0)));
    assert_eq!(blocks[1].parent, Some((0, 1)));
    let Action::DefineFunction2(f) = &blocks[0].ops[1].action else {
        return Err("wrong action".into());
    };
    assert_eq!(f.register_count, 2);
    assert_eq!(f.params[0].register_index.map(|i| i.get()), Some(2));
    assert!(
        disassemble_avm1(&bytes, 8, "test")
            .to_pcode_text()
            .contains("register_2:n")
    );
    let mut bad = bytes;
    bad[22] = 0xfe;
    let parsed = disassemble_avm1(&bad, 8, "test");
    assert_eq!(parsed.error_count(), 1);
    assert!(parsed.blocks[0].error.is_none());
    Ok(())
}

#[test]
fn discover_nested_sprite_and_legacy_button_scripts() -> Result<(), Box<dyn std::error::Error>> {
    let tags = [
        Tag::DefineSprite(Sprite {
            id: 1,
            num_frames: 2,
            tags: vec![
                Tag::ShowFrame,
                Tag::DoAction(&[7, 0]),
                Tag::DefineSprite(Sprite {
                    id: 2,
                    num_frames: 1,
                    tags: vec![Tag::DoAction(&[6, 0]), Tag::ShowFrame],
                }),
                Tag::ShowFrame,
            ],
        }),
        Tag::Unknown {
            tag_code: 7,
            data: &[3, 0, 0, 7, 0],
        },
    ];
    let mut bytes = Vec::new();
    swf::write::write_swf(&Header::default_with_swf_version(8), &tags, &mut bytes)?;
    let movie = SwfIndex::from_bytes(&bytes)?;
    let scripts = movie.scripts().collect::<Result<Vec<_>, _>>()?;
    assert_eq!(scripts.len(), 3);
    assert!(scripts.iter().all(|s| s.vm == Vm::Avm1));
    assert!(scripts[0].stem.contains("frame2"));
    assert!(scripts[1].stem.contains("sprite_2"));
    assert!(scripts[2].trigger.is_some());
    Ok(())
}

#[test]
fn metadata_and_output_budgets_do_not_follow_untrusted_counts() {
    let mut bytes = vec![16, 0, 46, 0, 0, 0, 0, 0, 0, 0, 2, 0x1d, 1, 1, 1];
    bytes.extend_from_slice(&[0, 0, 0, 0, 0]);
    assert!(Abc::parse(&bytes).is_ok_and(|abc| abc.pool.name(1).is_err()));
    for n in 4..bytes.len() - 5 {
        let mut broken = bytes.clone();
        broken[n..n + 5].copy_from_slice(&[255, 255, 255, 255, 3]);
        let _ = disassemble_abc(&broken, "bad");
    }
    let bad_pool = [0x88, 2, 0, 0xff, 0xff, 0];
    assert_eq!(disassemble_avm1(&bad_pool, 8, "bad").error_count(), 1);
}
