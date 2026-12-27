//! Budgeted simplification of lifted SSA. No bytecode is executed.
mod constants;
mod flow;

use rffd_decompiler::{
    Budget, DecompileError, IrInstruction as I, MethodIr, MethodTransform, identifier,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors produced by a deobfuscation pass.
#[derive(Debug, Error)]
pub enum DeobfError {
    #[error("deobfuscation pass '{pass}' failed: {message}")]
    PassFailed { pass: &'static str, message: String },
    #[error(transparent)]
    Analysis(#[from] DecompileError),
}

/// Statistics returned after running a [`DeobfPass`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PassStats {
    pub changed: bool,
    pub removed_instructions: usize,
    pub simplified_blocks: usize,
    pub folded_values: usize,
    pub renamed_locals: usize,
}

/// A pass can override `run_bounded` to share the lifter's per-method budget.
pub trait DeobfPass: Send + Sync {
    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    fn run(&self, ir: &mut MethodIr) -> Result<PassStats, DeobfError>;

    fn run_bounded(&self, ir: &mut MethodIr, budget: &mut Budget) -> Result<PassStats, DeobfError> {
        budget.spend(ir.instructions().count())?;
        let stats = self.run(ir)?;
        budget.spend(1)?;
        Ok(stats)
    }
}

/// Composable fixed-point deobfuscation pipeline.
pub struct DeobfPipeline {
    passes: Vec<Box<dyn DeobfPass>>,
    max_iterations: usize,
}

impl Default for DeobfPipeline {
    fn default() -> Self {
        let mut pipeline = Self::new(12);
        pipeline.add_pass(NopEliminationPass);
        pipeline.add_pass(RENAME_LOCALS);
        pipeline.add_pass(FOLD_CONSTANTS);
        pipeline.add_pass(SIMPLIFY_FLOW);
        pipeline.add_pass(REMOVE_DEAD_CODE);
        pipeline.add_pass(UNFLATTEN);
        pipeline
    }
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
        self.run_bounded(ir, &mut Budget::default())
    }

    pub fn run_bounded(
        &self,
        ir: &mut MethodIr,
        budget: &mut Budget,
    ) -> Result<PassStats, DeobfError> {
        check(ir, budget)?;
        let mut total = PassStats::default();
        for _ in 0..self.max_iterations {
            let mut iteration_changed = false;
            for pass in &self.passes {
                let stats = pass.run_bounded(ir, budget)?;
                if stats.changed {
                    iteration_changed = true;
                    total.changed = true;
                    check(ir, budget)?;
                }
                total.removed_instructions += stats.removed_instructions;
                total.simplified_blocks += stats.simplified_blocks;
                total.folded_values += stats.folded_values;
                total.renamed_locals += stats.renamed_locals;
            }
            if !iteration_changed {
                break;
            }
        }
        if total.changed && ir.is_ssa {
            rffd_decompiler::infer_types(ir, budget)?;
        }
        Ok(total)
    }
}

impl MethodTransform for DeobfPipeline {
    fn transform(&self, ir: &mut MethodIr, budget: &mut Budget) -> rffd_decompiler::Result<()> {
        self.run_bounded(ir, budget)
            .map(|_| ())
            .map_err(|err| match err {
                DeobfError::Analysis(e) => e,
                other => DecompileError::Transform(other.to_string()),
            })
    }
}

fn check(ir: &MethodIr, budget: &mut Budget) -> rffd_decompiler::Result<()> {
    let limits = budget.limits();
    if ir.value_count() > limits.values || ir.cfg.blocks.len() > limits.blocks {
        return Err(DecompileError::Limit("IR size"));
    }
    for block in &ir.cfg.blocks {
        budget.spend(1 + block.instructions.len() + block.successors.len())?;
    }
    ir.validate()
}

pub struct BuiltIn {
    name: &'static str,
    description: &'static str,
    pass: fn(&mut MethodIr, &mut Budget) -> rffd_decompiler::Result<PassStats>,
}

impl DeobfPass for BuiltIn {
    fn name(&self) -> &'static str {
        self.name
    }
    fn description(&self) -> &'static str {
        self.description
    }
    fn run(&self, ir: &mut MethodIr) -> Result<PassStats, DeobfError> {
        self.run_bounded(ir, &mut Budget::default())
    }
    fn run_bounded(&self, ir: &mut MethodIr, budget: &mut Budget) -> Result<PassStats, DeobfError> {
        if !ir.is_ssa {
            return Ok(PassStats::default());
        }
        check(ir, budget)?;
        Ok((self.pass)(ir, budget)?)
    }
}

pub const FOLD_CONSTANTS: BuiltIn = BuiltIn {
    name: "constants",
    description: "Fold primitive arithmetic, literal strings and integer identities",
    pass: constants::fold,
};
pub const SIMPLIFY_FLOW: BuiltIn = BuiltIn {
    name: "predicates",
    description: "Select provable branch and switch outcomes and prune unreachable edges",
    pass: flow::simplify,
};
pub const REMOVE_DEAD_CODE: BuiltIn = BuiltIn {
    name: "dead-code",
    description: "Remove unused pure SSA definitions without deleting observable operations",
    pass: flow::dead_code,
};
pub const UNFLATTEN: BuiltIn = BuiltIn {
    name: "unflatten",
    description: "Thread constant-state predecessor edges through pure switch dispatchers",
    pass: flow::unflatten,
};
pub const RENAME_LOCALS: BuiltIn = BuiltIn {
    name: "locals",
    description: "Give encoded and confusable non-parameter locals distinct short names",
    pass: rename,
};

// AVM1 action sub-blocks can share registers with their enclosing block.
// Only the AVM2 frame has a reserved receiver in local zero.
fn private_registers(ir: &MethodIr) -> bool {
    ir.instructions().any(|i| {
        matches!(
            i,
            I::Local {
                register: 0,
                parameter: true,
                ..
            }
        )
    })
}

fn rename(ir: &mut MethodIr, budget: &mut Budget) -> rffd_decompiler::Result<PassStats> {
    let mut stats = PassStats::default();
    for block in &mut ir.cfg.blocks {
        for ins in &mut block.instructions {
            if let I::Local {
                name,
                register,
                parameter: false,
                ..
            } = ins
            {
                budget.spend(1 + name.len())?;
                let new = format!("__rffd_reg{register}");
                if *name != new
                    && (identifier(name) != *name
                        || name.len() >= 4
                            && name
                                .bytes()
                                .all(|b| matches!(b, b'0' | b'O' | b'I' | b'l' | b'1')))
                {
                    *name = new;
                    stats.renamed_locals += 1;
                    stats.changed = true;
                }
            }
        }
    }
    Ok(stats)
}

/// Strip `nop` instructions from raw IR blocks.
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
            ..PassStats::default()
        })
    }
}
