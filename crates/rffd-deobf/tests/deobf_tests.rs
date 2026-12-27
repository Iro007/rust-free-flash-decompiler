use rffd_core::{Vm, avm1::action_blocks};
use rffd_decompiler::{
    ActionScript, BasicBlock, Binary, BlockId, Budget, ControlFlowGraph, Decompiler, EdgeKind as E,
    Expr, IrInstruction, IrInstruction as I, Limits, Literal as L, Location, MethodIr,
    Operation as O, Property, SsaValue as V, Type, lift_avm1,
};
use rffd_deobf::{DeobfPass, DeobfPipeline, NopEliminationPass, UNFLATTEN};

type Result = std::result::Result<(), Box<dyn std::error::Error>>;

fn method(blocks: Vec<BasicBlock>) -> MethodIr {
    MethodIr {
        method_index: 0,
        name: "test".into(),
        is_ssa: true,
        cfg: ControlFlowGraph {
            entry: BlockId(0),
            blocks,
        },
    }
}

fn block(id: usize, instructions: Vec<I>, successors: &[(usize, E)]) -> BasicBlock {
    BasicBlock {
        id: BlockId(id),
        start_offset: 10 * id,
        instructions,
        successors: successors.iter().map(|&(id, e)| (BlockId(id), e)).collect(),
    }
}

fn def(v: u32, op: O, args: &[u32]) -> I {
    I::Def {
        dest: V(v),
        expr: Expr {
            op,
            args: args.iter().copied().map(V).collect(),
        },
        ty: Type::Any,
        offset: 0,
    }
}

fn constant(v: u32, n: i32) -> I {
    def(v, O::Const(L::Int(n)), &[])
}

fn local(v: u32, name: &str, parameter: bool) -> I {
    I::Local {
        register: v,
        dest: V(v),
        name: name.into(),
        ty: Type::Int,
        parameter,
    }
}

fn ret(v: u32) -> I {
    I::Return { value: Some(V(v)) }
}

#[test]
fn fold_and_prune_leave_a_valid_join_and_observable_reads() -> Result {
    let mut ir = method(vec![
        block(
            0,
            vec![
                local(0, "this", true),
                local(1, "IIl0O", false),
                def(2, O::Get(Property::Named("count".into())), &[0]),
                constant(3, 6),
                constant(4, 7),
                def(5, O::Binary(Binary::MulInt), &[3, 4]),
                constant(6, 42),
                def(7, O::Binary(Binary::StrictEq), &[5, 6]),
                I::Branch(V(7)),
            ],
            &[(1, E::TrueBranch), (2, E::FalseBranch)],
        ),
        block(
            1,
            vec![
                def(8, O::Const(L::String("he".into())), &[]),
                def(9, O::Const(L::String("llo".into())), &[]),
                def(10, O::Binary(Binary::Add), &[8, 9]),
            ],
            &[(3, E::UnconditionalJump)],
        ),
        block(2, vec![constant(11, -1)], &[(3, E::Fallthrough)]),
        block(
            3,
            vec![
                I::Phi {
                    dest: V(12),
                    ty: Type::Any,
                    location: Location::Stack(0),
                    incoming: vec![(BlockId(1), V(10)), (BlockId(2), V(11))],
                },
                ret(12),
            ],
            &[],
        ),
    ]);
    let pass = DeobfPipeline::default();
    let stats = pass.run(&mut ir)?;
    assert_eq!((stats.folded_values, stats.renamed_locals), (3, 1));
    assert!(stats.simplified_blocks >= 2 && stats.removed_instructions > 0);
    ir.validate()?;
    assert!(!pass.run(&mut ir)?.changed);
    let text = ActionScript::default().decompile(&ir)?.source;
    assert!(
        text.contains("this.count;") && text.contains("return \"hello\";"),
        "{text}"
    );
    Ok(())
}

fn state_machine() -> MethodIr {
    method(vec![
        block(
            0,
            vec![local(0, "n", true), I::Branch(V(0))],
            &[(1, E::TrueBranch), (2, E::FalseBranch)],
        ),
        block(1, vec![constant(1, 0)], &[(3, E::UnconditionalJump)]),
        block(2, vec![constant(2, -1)], &[(3, E::UnconditionalJump)]),
        block(
            3,
            vec![
                I::Phi {
                    dest: V(3),
                    ty: Type::Int,
                    location: Location::Register(1),
                    incoming: vec![(BlockId(1), V(1)), (BlockId(2), V(2))],
                },
                I::Switch(V(3)),
            ],
            &[(4, E::SwitchCase(0)), (5, E::SwitchDefault)],
        ),
        block(4, vec![constant(4, 7), ret(4)], &[]),
        block(5, vec![constant(5, 8), ret(5)], &[]),
    ])
}

#[test]
fn dispatcher_threads_only_proven_states() -> Result {
    let mut ir = state_machine();
    let stats = DeobfPipeline::default().run(&mut ir)?;
    assert!(stats.changed);
    let text = ActionScript::default().decompile(&ir)?.source;
    assert!(
        text.contains("if (n)")
            && !text.contains("switch")
            && text.contains("return 7;")
            && text.contains("return 8;"),
        "{text}"
    );
    for hidden in [
        def(6, O::Get(Property::Dynamic), &[0, 3]),
        I::Effect {
            offset: 0,
            expr: Expr {
                op: O::Call,
                args: vec![V(0)],
            },
        },
    ] {
        let mut ir = state_machine();
        ir.cfg.blocks[3].instructions.insert(1, hidden);
        assert!(!UNFLATTEN.run(&mut ir)?.changed);
    }
    let mut ir = state_machine();
    ir.cfg.blocks[4].instructions.push(ret(3));
    assert!(!UNFLATTEN.run(&mut ir)?.changed);
    let mut ir = state_machine();
    ir.cfg.blocks[1].instructions[0] = def(1, O::Copy, &[0]);
    assert!(!UNFLATTEN.run(&mut ir)?.changed);
    Ok(())
}

#[test]
fn avm1_string_folding_preserves_trace() -> Result {
    let bytes = [0x96, 6, 0, 0, b'a', 0, 0, b'b', 0, 0x21, 0x26, 0];
    let blocks = action_blocks(&bytes, 7, "frame");
    let mut ir = lift_avm1(&blocks, 0, 7, &mut Budget::default())?;
    assert!(DeobfPipeline::default().run(&mut ir)?.folded_values > 0);
    assert_eq!(
        ActionScript { vm: Vm::Avm1 }.decompile(&ir)?.source,
        "trace(\"ab\");\n"
    );
    Ok(())
}

fn simplify_actions(
    bytes: &[u8],
    version: u8,
) -> std::result::Result<String, Box<dyn std::error::Error>> {
    let blocks = action_blocks(bytes, version, "frame");
    let mut ir = lift_avm1(&blocks, 0, version, &mut Budget::default())?;
    DeobfPipeline::default().run(&mut ir)?;
    Ok(ActionScript { vm: Vm::Avm1 }.decompile(&ir)?.source)
}

#[test]
fn typeof_null_depends_on_the_vm() -> Result {
    assert_eq!(
        simplify_actions(&[0x96, 1, 0, 2, 0x44, 0x26, 0], 7)?,
        "trace(\"null\");\n"
    );
    let mut ir = method(vec![block(
        0,
        vec![
            def(0, O::Const(L::Null), &[]),
            def(1, O::Unary(rffd_decompiler::Unary::TypeOf), &[0]),
            ret(1),
        ],
        &[],
    )]);
    DeobfPipeline::default().run(&mut ir)?;
    assert!(
        ActionScript::default()
            .decompile(&ir)?
            .source
            .contains("return \"object\";")
    );
    Ok(())
}

#[test]
fn string_zero_is_false_before_swf_seven() -> Result {
    let actions = [
        0x96, 3, 0, 0, b'0', 0, 0x9d, 2, 0, 7, 0, 0x96, 3, 0, 0, b'F', 0, 0x26, 0x96, 3, 0, 0,
        b'T', 0, 0x26, 0,
    ];
    for version in [4, 6, 7] {
        let text = simplify_actions(&actions, version)?;
        assert_eq!(
            text.contains("trace(\"F\");"),
            version < 7,
            "{version}: {text}"
        );
        assert!(text.contains("trace(\"T\");"));
        let negated = simplify_actions(&[0x96, 3, 0, 0, b'0', 0, 0x12, 0x26, 0], version)?;
        assert_eq!(negated, format!("trace({});\n", version < 7));
    }
    Ok(())
}

#[test]
fn invalid_or_oversized_methods_fail_without_indexing_bad_values() {
    let mut ir = state_machine();
    let pipeline = DeobfPipeline::default();
    let mut budget = Budget::new(Limits {
        work: 8,
        ..Limits::default()
    });
    assert!(pipeline.run_bounded(&mut ir, &mut budget).is_err());
    ir.cfg.blocks[0].instructions.push(ret(u32::MAX));
    assert!(pipeline.run(&mut ir).is_err());
    ir.cfg.blocks[0].instructions.pop();
    ir.cfg.blocks[2].successors[0].0 = BlockId(1000);
    assert!(pipeline.run(&mut ir).is_err());
}

#[test]
fn nop_elimination_pass_removes_nops() {
    let mut ir = MethodIr {
        method_index: 0,
        name: "obfuscated".to_string(),
        is_ssa: false,
        cfg: ControlFlowGraph {
            entry: BlockId(0),
            blocks: vec![BasicBlock {
                id: BlockId(0),
                start_offset: 0,
                instructions: vec![
                    IrInstruction::RawOp {
                        offset: 0,
                        opcode: 0x02,
                        mnemonic: "nop".to_string(),
                        operands: String::new(),
                    },
                    IrInstruction::RawOp {
                        offset: 1,
                        opcode: 0x47,
                        mnemonic: "returnvoid".to_string(),
                        operands: String::new(),
                    },
                    IrInstruction::RawOp {
                        offset: 2,
                        opcode: 0x02,
                        mnemonic: "nop".to_string(),
                        operands: String::new(),
                    },
                ],
                successors: vec![],
            }],
        },
    };

    let mut pipeline = DeobfPipeline::new(4);
    pipeline.add_pass(NopEliminationPass);
    let Ok(stats) = pipeline.run(&mut ir) else {
        panic!("pipeline failed");
    };
    assert!(stats.changed);
    assert_eq!(stats.removed_instructions, 2);
    assert_eq!(ir.cfg.blocks[0].instructions.len(), 1);
}
