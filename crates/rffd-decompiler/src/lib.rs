use rffd_core::MethodDisasm;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors returned during IR/CFG/SSA construction or decompilation.
#[derive(Debug, Error)]
pub enum DecompileError {
    #[error("method #{method_index} contains faulted bytecode: {reason}")]
    FaultedBytecode { method_index: usize, reason: String },

    #[error("CFG construction failed: {0}")]
    CfgError(String),

    #[error("not yet implemented (scheduled for Phase 2): {0}")]
    Unimplemented(&'static str),
}

/// Unique identifier for a basic block inside a [`ControlFlowGraph`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct BlockId(pub usize);

/// Directed control-flow edge classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EdgeKind {
    Fallthrough,
    UnconditionalJump,
    TrueBranch,
    FalseBranch,
    SwitchCase(i32),
    ExceptionHandler,
}

/// SSA-typed intermediate representation value reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SsaValue(pub u32);

/// High-level IR instruction inside a basic block (Phase 2 foundation).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum IrInstruction {
    /// Raw P-code instruction lifted directly before full SSA lowering.
    RawOp {
        offset: usize,
        opcode: u8,
        mnemonic: String,
        operands: String,
    },
    /// Phi node merging SSA values at control-flow join points.
    Phi {
        dest: SsaValue,
        incoming: Vec<(BlockId, SsaValue)>,
    },
    /// Return statement.
    Return { value: Option<SsaValue> },
}

/// A single basic block in a method's control-flow graph.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BasicBlock {
    pub id: BlockId,
    pub start_offset: usize,
    pub instructions: Vec<IrInstruction>,
    pub successors: Vec<(BlockId, EdgeKind)>,
}

/// Control-flow graph for a single method.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlFlowGraph {
    pub entry: BlockId,
    pub blocks: Vec<BasicBlock>,
}

/// Intermediate representation of a single AVM2 or AVM1 method.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MethodIr {
    pub method_index: usize,
    pub name: String,
    pub cfg: ControlFlowGraph,
    pub is_ssa: bool,
}

/// Result of decompiling a method to structured ActionScript source.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecompileResult {
    pub method_index: usize,
    pub name: String,
    pub source: String,
    pub warnings: Vec<String>,
}

/// Trait for constructing a [`ControlFlowGraph`] from disassembled P-code.
pub trait CfgBuilder: Send + Sync {
    fn build_cfg(&self, disasm: &MethodDisasm) -> Result<ControlFlowGraph, DecompileError>;
}

/// Trait for lowering a [`MethodIr`] into structured ActionScript source code.
pub trait Decompiler: Send + Sync {
    fn decompile(&self, ir: &MethodIr) -> Result<DecompileResult, DecompileError>;
}

/// Baseline linear CFG builder that lifts a [`MethodDisasm`] into a single-block CFG
/// or splits at basic control-flow terminators (Phase 2 scaffold).
#[derive(Debug, Default)]
pub struct LinearCfgBuilder;

impl CfgBuilder for LinearCfgBuilder {
    fn build_cfg(&self, disasm: &MethodDisasm) -> Result<ControlFlowGraph, DecompileError> {
        if let Some(reason) = &disasm.error {
            return Err(DecompileError::FaultedBytecode {
                method_index: disasm.method_index,
                reason: reason.clone(),
            });
        }

        let mut blocks = Vec::new();
        let mut current_ins = Vec::new();
        let mut block_start = disasm.instructions.first().map_or(0, |i| i.offset);

        for ins in &disasm.instructions {
            let is_term = matches!(
                ins.mnemonic.as_str(),
                "jump"
                    | "returnvoid"
                    | "returnvalue"
                    | "throw"
                    | "lookupswitch"
                    | "Jump"
                    | "Return"
                    | "End"
            ) || ins.mnemonic.starts_with("if");

            current_ins.push(IrInstruction::RawOp {
                offset: ins.offset,
                opcode: ins.opcode,
                mnemonic: ins.mnemonic.clone(),
                operands: ins.operands.clone(),
            });

            if is_term {
                let id = BlockId(blocks.len());
                blocks.push(BasicBlock {
                    id,
                    start_offset: block_start,
                    instructions: std::mem::take(&mut current_ins),
                    successors: Vec::new(),
                });
                block_start = ins.offset.saturating_add(1);
            }
        }

        if !current_ins.is_empty() || blocks.is_empty() {
            let id = BlockId(blocks.len());
            blocks.push(BasicBlock {
                id,
                start_offset: block_start,
                instructions: current_ins,
                successors: Vec::new(),
            });
        }

        // Link sequential fallthrough edges for non-unconditional blocks.
        let count = blocks.len();
        for (i, block) in blocks
            .iter_mut()
            .enumerate()
            .take(count.saturating_sub(1))
        {
            let ends_unconditional = block.instructions.last().is_some_and(|ins| {
                matches!(
                    ins,
                    IrInstruction::RawOp { mnemonic, .. }
                        if matches!(
                            mnemonic.as_str(),
                            "jump" | "returnvoid" | "returnvalue" | "throw" | "Return" | "End"
                        )
                )
            });
            if !ends_unconditional {
                block
                    .successors
                    .push((BlockId(i + 1), EdgeKind::Fallthrough));
            }
        }

        Ok(ControlFlowGraph {
            entry: BlockId(0),
            blocks,
        })
    }
}
