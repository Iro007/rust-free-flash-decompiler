use rffd_core::{Instruction, MethodDisasm};
use rffd_decompiler::{CfgBuilder, DecompileError, LinearCfgBuilder};

#[test]
fn linear_cfg_splits_on_terminators() {
    let disasm = MethodDisasm {
        method_index: 0,
        name: "test_fn".to_string(),
        max_stack: 2,
        local_count: 1,
        instructions: vec![
            Instruction {
                offset: 0,
                opcode: 0x26,
                mnemonic: "pushtrue".to_string(),
                operands: String::new(),
            },
            Instruction {
                offset: 1,
                opcode: 0x12,
                mnemonic: "iffalse".to_string(),
                operands: "-> 0x0005".to_string(),
            },
            Instruction {
                offset: 5,
                opcode: 0x47,
                mnemonic: "returnvoid".to_string(),
                operands: String::new(),
            },
        ],
        error: None,
    };

    let builder = LinearCfgBuilder;
    let Ok(cfg) = builder.build_cfg(&disasm) else {
        panic!("expected valid CFG");
    };
    assert_eq!(cfg.blocks.len(), 2);
    assert_eq!(cfg.blocks[0].successors.len(), 1);
    assert!(cfg.blocks[1].successors.is_empty());
}

#[test]
fn linear_cfg_rejects_faulted_method() {
    let disasm = MethodDisasm {
        method_index: 3,
        name: "broken".to_string(),
        max_stack: 0,
        local_count: 0,
        instructions: vec![],
        error: Some("bad opcode".to_string()),
    };
    let builder = LinearCfgBuilder;
    assert!(matches!(
        builder.build_cfg(&disasm),
        Err(DecompileError::FaultedBytecode {
            method_index: 3,
            ..
        })
    ));
}
