use rffd_decompiler::MethodIr;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors produced by a deobfuscation pass.
#[derive(Debug, Error)]
pub enum DeobfError {
    #[error("deobfuscation pass '{pass}' failed: {message}")]
    PassFailed { pass: &'static str, message: String },
}

/// Statistics returned after running a [`DeobfPass`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PassStats {
    pub changed: bool,
    pub removed_instructions: usize,
    pub simplified_blocks: usize,
}

/// Modular deobfuscation pass operating on a method's IR/CFG (Phase 3 foundation).
pub trait DeobfPass: Send + Sync {
    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    fn run(&self, ir: &mut MethodIr) -> Result<PassStats, DeobfError>;
}

/// Composable fixed-point deobfuscation pipeline.
#[derive(Default)]
pub struct DeobfPipeline {
    passes: Vec<Box<dyn DeobfPass>>,
    max_iterations: usize,
}

impl DeobfPipeline {
    pub fn new(max_iterations: usize) -> Self {
        Self {
            passes: Vec::new(),
            max_iterations: max_iterations.max(1),
        }
    }

    pub fn add_pass<P: DeobfPass + 'static>(&mut self, pass: P) {
        self.passes.push(Box::new(pass));
    }

    pub fn run(&self, ir: &mut MethodIr) -> Result<PassStats, DeobfError> {
        let mut total = PassStats::default();
        for _ in 0..self.max_iterations {
            let mut iteration_changed = false;
            for pass in &self.passes {
                let stats = pass.run(ir)?;
                if stats.changed {
                    iteration_changed = true;
                    total.changed = true;
                }
                total.removed_instructions += stats.removed_instructions;
                total.simplified_blocks += stats.simplified_blocks;
            }
            if !iteration_changed {
                break;
            }
        }
        Ok(total)
    }
}

/// Example built-in pass that strips `nop` instructions from raw IR blocks.
#[derive(Debug, Default)]
pub struct NopEliminationPass;

impl DeobfPass for NopEliminationPass {
    fn name(&self) -> &'static str {
        "nop-elimination"
    }

    fn description(&self) -> &'static str {
        "Removes redundant AVM2 nop instructions from basic blocks"
    }

    fn run(&self, ir: &mut MethodIr) -> Result<PassStats, DeobfError> {
        let mut removed = 0usize;
        for block in &mut ir.cfg.blocks {
            let before = block.instructions.len();
            block.instructions.retain(|ins| {
                !matches!(
                    ins,
                    rffd_decompiler::IrInstruction::RawOp { mnemonic, .. } if mnemonic == "nop"
                )
            });
            removed += before.saturating_sub(block.instructions.len());
        }
        Ok(PassStats {
            changed: removed > 0,
            removed_instructions: removed,
            simplified_blocks: 0,
        })
    }
}
