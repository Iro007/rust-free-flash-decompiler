use rffd_decompiler::{BasicBlock, BlockId, ControlFlowGraph, IrInstruction, MethodIr};
use rffd_deobf::{DeobfPipeline, NopEliminationPass};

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
