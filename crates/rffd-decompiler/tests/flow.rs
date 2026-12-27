mod common;

use common::{abc, lift};
use rffd_core::{
    abc::{Abc, Exception},
    avm1::action_blocks,
};
use rffd_decompiler::{
    BlockId as Id, Budget, DecompileError, EdgeKind as E, IrInstruction as I, Limits, Location,
    Operation, Result, Type, lift_avm1, lift_avm2,
};
use std::time::Duration;

#[test]
fn diamond_has_exact_dominators_frontiers_and_one_stack_phi() -> Result<()> {
    let ir = lift(&[
        0xd1, 0x12, 6, 0, 0, // n ? ...
        0x24, 1, 0x10, 2, 0, 0, 0x24, 2, 0x48,
    ])?;
    let cfg = &ir.cfg;
    assert!(ir.is_ssa);
    assert_eq!(
        cfg.blocks[0].successors,
        [(Id(1), E::TrueBranch), (Id(2), E::FalseBranch)]
    );
    assert_eq!(cfg.blocks[3].start_offset, 13);
    let dom = cfg.dominance(&mut Budget::default())?;
    assert_eq!(dom.immediate, [None, Some(Id(0)), Some(Id(0)), Some(Id(0))]);
    assert_eq!(dom.frontier, [vec![], vec![Id(3)], vec![Id(3)], vec![]]);
    assert!(!dom.dominates(Id(2), Id(3)));
    assert!(dom.dominates(Id(0), Id(3)));
    let post = cfg.post_dominance(&mut Budget::default())?;
    assert_eq!(
        post.immediate,
        [Some(Id(3)), Some(Id(3)), Some(Id(3)), None]
    );
    let phis = ir
        .instructions()
        .filter(|i| matches!(i, I::Phi { .. }))
        .collect::<Vec<_>>();
    assert!(matches!(phis.as_slice(),
        [I::Phi {location: Location::Stack(0), ty: Type::Int, incoming, ..}] if incoming.len() == 2));
    ir.validate()
}

#[test]
fn loop_back_edge_supplies_typed_register_versions() -> Result<()> {
    let ir = lift(&[
        0x24, 0, 0xd6, 0xd2, 0xd1, 0x18, 6, 0, 0, // if (i >= n) exit
        0xc2, 2, 0x10, 0xf4, 0xff, 0xff, 0xd2, 0x48,
    ])?;
    assert_eq!(ir.cfg.blocks[2].successors, [(Id(1), E::UnconditionalJump)]);
    let dom = ir.cfg.dominance(&mut Budget::default())?;
    assert!(dom.dominates(Id(1), Id(2)));
    assert_eq!(dom.frontier[2], [Id(1)]);
    assert_eq!(dom.frontier[1], [Id(1)]);
    assert!(matches!(ir.cfg.blocks[1].instructions.first(),
        Some(I::Phi {location: Location::Register(2), ty: Type::Int, incoming, ..})
            if incoming[0].0 == Id(0) && incoming[1].0 == Id(2)));
    let ir = lift(&[0xc3, 1, 0xd1, 0x11, 0xf9, 255, 255, 0xd1, 0x48])?;
    assert_eq!(ir.cfg.blocks.len(), 3);
    assert!(matches!(
        ir.cfg.blocks[1].instructions.first(),
        Some(I::Phi {
            location: Location::Register(1),
            ty: Type::Int,
            ..
        })
    ));
    ir.validate()
}

#[test]
fn switch_targets_are_relative_to_the_opcode_not_the_table_end() -> Result<()> {
    let ir = lift(&[
        0xd1, 0x1b, 17, 0, 0, 1, 11, 0, 0, 14, 0, 0, 0x24, 10, 0x48, 0x24, 20, 0x48, 0x24, 30, 0x48,
    ])?;
    assert_eq!(
        ir.cfg.blocks[0].successors,
        [
            (Id(3), E::SwitchDefault),
            (Id(1), E::SwitchCase(0)),
            (Id(2), E::SwitchCase(1)),
        ]
    );
    assert!(matches!(
        ir.cfg.blocks[0].instructions.last(),
        Some(I::Switch(_))
    ));
    ir.validate()
}

#[test]
fn handlers_start_with_an_exception_value_and_regions_are_half_open() -> Result<()> {
    let raw = abc(
        &[0xd1, 0x03, 0x29, 0x24, 0, 0x48],
        &[Exception {
            from: 0,
            to: 2,
            target: 2,
            ty: 6,
            name: 7,
        }],
    );
    let ir = lift_avm2(&Abc::parse(&raw)?, 0, &mut Budget::default())?;
    assert_eq!(ir.cfg.blocks[0].successors, [(Id(1), E::ExceptionHandler)]);
    assert_eq!(ir.cfg.blocks[1].successors, []);
    assert!(matches!(ir.cfg.blocks[1].instructions.first(),
        Some(I::Def {ty: Type::Named(name), expr, ..})
        if name == "Error" && expr.op == Operation::Caught("failure".into())));
    ir.validate()
}

#[test]
fn avm1_uses_end_relative_offsets_and_propagates_constant_pool_values() -> Result<()> {
    let bytes = [
        0x88, 6, 0, 2, 0, b'a', 0, b'b', 0, 0x96, 2, 0, 5, 1, 0x9d, 2, 0, 10, 0, 0x96, 2, 0, 8, 0,
        0x99, 2, 0, 5, 0, 0x96, 2, 0, 8, 1, 0x26, 0,
    ];
    let ir = lift_avm1(
        &action_blocks(&bytes, 8, "root"),
        0,
        8,
        &mut Budget::default(),
    )?;
    assert_eq!(
        ir.cfg.blocks[0].successors,
        [(Id(2), E::TrueBranch), (Id(1), E::FalseBranch)]
    );
    assert!(matches!(
        ir.cfg.blocks[3].instructions.first(),
        Some(I::Phi {
            ty: Type::String,
            location: Location::Stack(0),
            ..
        })
    ));
    assert!(
        matches!(ir.cfg.blocks[3].instructions.last(), Some(I::Effect {expr, ..})
        if expr.op == Operation::Intrinsic("trace".into()))
    );
    ir.validate()
}

#[test]
fn normal_entry_to_catch_preserves_the_ordinary_operand_stack() -> Result<()> {
    for (code, target, mixed) in [
        (&[0xd1, 0x10, 0, 0, 0, 0x48][..], 5, false),
        (&[0xd0, 0x66, 5, 0x10, 0, 0, 0, 0x48][..], 7, true),
    ] {
        let raw = abc(
            code,
            &[Exception {
                from: 0,
                to: target,
                target,
                ty: 6,
                name: 7,
            }],
        );
        let ir = lift_avm2(&Abc::parse(&raw)?, 0, &mut Budget::default())?;
        let returned = ir
            .instructions()
            .find_map(|i| match i {
                I::Return { value } => *value,
                _ => None,
            })
            .ok_or_else(|| DecompileError::Invalid("missing return value".into()))?;
        if mixed {
            assert!(ir.instructions().any(|i| matches!(i, I::Phi {
                dest, location: Location::Stack(0), incoming, ..
            } if *dest == returned && incoming.len() == 2 && incoming[0].1 != incoming[1].1)));
        } else {
            assert!(ir.instructions().any(|i| matches!(i, I::Local {
                register: 1, dest, ..
            } if *dest == returned)));
        }
    }
    Ok(())
}

#[test]
fn total_conversions_do_not_add_a_post_assignment_exception_path() -> Result<()> {
    for op in [0x76, 0x81, 0x82, 0x95] {
        let raw = abc(
            &[0xd0, 0x66, 5, 0xd5, 0xd1, op, 0x29, 0x47, 0x29, 0xd1, 0x48],
            &[Exception {
                from: 0,
                to: 7,
                target: 8,
                ty: 6,
                name: 7,
            }],
        );
        let ir = lift_avm2(&Abc::parse(&raw)?, 0, &mut Budget::default())?;
        assert!(ir.cfg.blocks[1].successor(E::ExceptionHandler).is_none());
        let original = ir.instructions().find_map(|i| match i {
            I::Local {
                dest, register: 1, ..
            } => Some(*dest),
            _ => None,
        });
        assert!(
            matches!(ir.instructions().last(), Some(I::Return {value}) if *value == original && value.is_some())
        );
    }
    Ok(())
}

#[test]
fn catch_cannot_observe_a_future_register_write() -> Result<()> {
    for (code, end) in [
        (&[0xd0, 0x66, 5, 0xd5, 0x47, 0x29, 0xd1, 0x48][..], 4),
        (&[0x92, 1, 0x47, 0x29, 0xd1, 0x48][..], 2),
    ] {
        let raw = abc(
            code,
            &[Exception {
                from: 0,
                to: end,
                target: end + 1,
                ty: 6,
                name: 7,
            }],
        );
        let ir = lift_avm2(&Abc::parse(&raw)?, 0, &mut Budget::default())?;
        let before = ir.instructions().find_map(|ins| match ins {
            I::Local {
                register: 1, dest, ..
            } => Some(*dest),
            _ => None,
        });
        assert!(before.is_some());
        assert!(matches!(ir.instructions().last(), Some(I::Return {value}) if *value == before));
    }
    let raw = abc(
        &[
            0xd0, 0x66, 5, 0xd5, 0xd0, 0x66, 4, 0xd5, 0x47, 0x29, 0xd1, 0x48,
        ],
        &[Exception {
            from: 0,
            to: 8,
            target: 9,
            ty: 6,
            name: 7,
        }],
    );
    let ir = lift_avm2(&Abc::parse(&raw)?, 0, &mut Budget::default())?;
    let writes = ir
        .instructions()
        .filter_map(|i| match i {
            I::Def { expr, dest, .. } if expr.op == Operation::Store(1) => Some(*dest),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(ir.instructions().any(|i| matches!(i,
        I::Phi {location: Location::Register(1), incoming, ..}
        if incoming.len() == 2 && incoming[1].1 == writes[0] && incoming.iter().all(|&(_, v)| v != writes[1]))));
    Ok(())
}

#[test]
fn enumeration_body_and_back_edge_use_advanced_registers() -> Result<()> {
    let ir = lift(&[
        0x24, 0, 0xd6, 0x32, 1, 2, 0x12, 8, 0, 0, 0xd1, 0xd2, 0x23, 0x29, 0x10, 0xf1, 255, 255,
        0x47,
    ])?;
    let mut advanced = vec![];
    let mut initial = vec![];
    let mut back_edge = vec![];
    for ins in ir.instructions() {
        match ins {
            I::Def { expr, dest, .. } => match expr.op {
                Operation::EnumerationIndex(_) | Operation::EnumerationObject(_) => {
                    advanced.push(*dest)
                }
                Operation::HasNext(..) => initial = expr.args.clone(),
                Operation::NextValue => assert_eq!(expr.args, advanced),
                _ => {}
            },
            I::Phi { incoming, .. } => back_edge.push(incoming[1].1),
            _ => {}
        }
    }
    assert_eq!(advanced.len(), 2);
    assert_eq!(advanced, back_edge);
    assert_ne!(advanced, initial);
    Ok(())
}

#[test]
fn property_search_keeps_name_mode_and_runtime_operands() -> Result<()> {
    use rffd_decompiler::Lookup;
    let ir = lift(&[0x5d, 4, 0x5e, 8, 0x5f, 8, 0x64, 0x47])?;
    let finds = ir
        .instructions()
        .filter_map(|i| match i {
            I::Def { expr, .. } => Some(&expr.op),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(matches!(finds.as_slice(), [
        Operation::Find {mode: Lookup::Strict, multiname: 4, name: a},
        Operation::Find {mode: Lookup::Property, multiname: 8, name: b},
        Operation::Find {mode: Lookup::Definition, multiname: 8, ..},
        Operation::Scope,
    ] if a == "trace" && b == "foo"));
    let raw = abc(&[0x20, 0x24, 1, 0x5d, 11, 0x48], &[]);
    let mut parsed = Abc::parse(&raw)?;
    parsed.pool.names.push(rffd_core::abc::Multiname::Runtime {
        name: None,
        attribute: false,
    });
    let ir = lift_avm2(&parsed, 0, &mut Budget::default())?;
    assert!(ir.instructions().any(|i| matches!(i, I::Def {expr, ..}
        if matches!(expr.op, Operation::Find { multiname: 11, .. }) && expr.args.len() == 2)));
    Ok(())
}

#[test]
fn skipped_pool_cannot_shadow_reaching_constants_in_parent_or_child() -> Result<()> {
    let bytes = [
        0x88, 4, 0, 1, 0, b'a', 0, 0x99, 2, 0, 7, 0, 0x88, 4, 0, 1, 0, b'b', 0, 0x96, 2, 0, 8, 0,
        0x26, 0x9b, 6, 0, b'f', 0, 0, 0, 6, 0, 0x96, 2, 0, 8, 0, 0x3e, 0,
    ];
    let blocks = action_blocks(&bytes, 8, "root");
    for index in 0..2 {
        let ir = lift_avm1(&blocks, index, 8, &mut Budget::default())?;
        assert!(ir.instructions().any(|i| matches!(i, I::Def {expr, ..}
            if expr.op == Operation::Const(rffd_decompiler::Literal::String("a".into())))));
    }
    let mut ambiguous = bytes.to_vec();
    ambiguous[7] = 0x9d;
    ambiguous.splice(7..7, [0x96, 2, 0, 5, 1]);
    let blocks = action_blocks(&ambiguous, 8, "root");
    for index in 0..2 {
        assert!(
            matches!(lift_avm1(&blocks, index, 8, &mut Budget::default()),
            Err(DecompileError::Unsupported(s)) if s.contains("path-dependent"))
        );
    }
    Ok(())
}

#[test]
fn drag_bounds_keep_minimum_then_maximum_coordinates() -> Result<()> {
    let mut bytes = vec![0x96, 27, 0];
    for value in [10, 20, 30, 40] {
        bytes.extend_from_slice(&[7, value, 0, 0, 0]);
    }
    bytes.extend_from_slice(&[5, 1, 5, 0, 0, b'x', 0, 0x27, 0]);
    let ir = lift_avm1(
        &action_blocks(&bytes, 8, "drag"),
        0,
        8,
        &mut Budget::default(),
    )?;
    let constants: Vec<_> = ir
        .instructions()
        .filter_map(|ins| match ins {
            I::Def { dest, expr, .. } if matches!(expr.op, Operation::Const(_)) => Some(*dest),
            _ => None,
        })
        .collect();
    let Some(I::Effect { expr, .. }) = ir.instructions().last() else {
        panic!("missing startDrag")
    };
    assert_eq!(expr.op, Operation::Intrinsic("startDrag".into()));
    assert_eq!(expr.args[2..], constants[..4]);
    Ok(())
}

#[test]
fn invalid_targets_depth_and_stack_merges_fail_locally() -> Result<()> {
    for bytes in [
        &[0x10, 1, 0, 0, 0x24, 0, 0x48][..], // jump to operand
        &[0x10, 0xf0, 255, 255],
        &[0xd1, 0x12, 2, 0, 0, 0x24, 1, 0x47],
        &[0x62, 4, 0x48],
        &[0x29],
        &[0x65, 0],
        &[0x24, 1, 0x24, 2, 0x41, 12],
    ] {
        assert!(lift(bytes).is_err(), "{bytes:?}");
    }
    let raw = abc(&[0xd1, 0x48], &[]);
    let parsed = Abc::parse(&raw)?;
    for limits in [
        Limits {
            timeout: Duration::ZERO,
            ..Limits::default()
        },
        Limits {
            work: 0,
            ..Limits::default()
        },
        Limits {
            instructions: 1,
            ..Limits::default()
        },
        Limits {
            values: 1,
            ..Limits::default()
        },
        Limits {
            text_bytes: 1,
            ..Limits::default()
        },
    ] {
        assert!(matches!(
            lift_avm2(&parsed, 0, &mut Budget::new(limits)),
            Err(DecompileError::Limit(_))
        ));
    }
    lift_avm2(&parsed, 0, &mut Budget::default())?.validate()
}

#[test]
fn arbitrary_operands_do_not_panic() -> Result<()> {
    use rffd_decompiler::{ActionScript, Decompiler};
    for opcode in 0..=255 {
        for args in [[0, 0, 0, 0], [1, 0, 0, 1], [255, 255, 255, 63]] {
            let mut bytes = vec![0xd1, 0xd1, 0xd1, 0xd1, opcode];
            bytes.extend_from_slice(&args);
            bytes.push(0x47);
            if let Ok(ir) = lift(&bytes) {
                ir.validate()?;
                let _ = ActionScript::default().decompile(&ir);
            }
            let blocks = action_blocks(&bytes[4..], 8, "x");
            if let Ok(ir) = lift_avm1(&blocks, 0, 8, &mut Budget::default()) {
                ir.validate()?;
                let _ = ActionScript {
                    vm: rffd_core::Vm::Avm1,
                }
                .decompile(&ir);
            }
        }
    }
    Ok(())
}
