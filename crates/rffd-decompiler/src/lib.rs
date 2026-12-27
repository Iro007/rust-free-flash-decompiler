//! Lazy bytecode lifting, control-flow analysis and ActionScript recovery.
mod cfg;
mod emit;
mod expr;
mod ir;
mod legacy;
mod lift;
mod names;
mod patterns;
mod source;
mod source_abc;
mod ssa;
mod structure;

pub use cfg::{CfgBuilder, Dominance, LinearCfgBuilder};
pub use emit::ActionScript;
pub use ir::*;
pub use legacy::lift_avm1;
pub use lift::{lift_avm2, lift_body};
pub use names::{identifier, type_name};
pub use source::{Diagnostic, SourceFile, SourceOptions, SourceReport};
pub use ssa::{infer_types, simplify_phis};

use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum DecompileError {
    #[error("method #{method_index} contains faulted bytecode: {reason}")]
    FaultedBytecode { method_index: usize, reason: String },
    #[error("CFG construction failed: {0}")]
    CfgError(String),
    #[error("invalid bytecode: {0}")]
    Invalid(String),
    #[error("method resource limit: {0}")]
    Limit(&'static str),
    #[error("unsupported construct: {0}")]
    Unsupported(String),
    #[error("method processing failed: {0}")]
    Transform(String),
}

impl From<String> for DecompileError {
    fn from(message: String) -> Self {
        Self::Invalid(message)
    }
}

pub type Result<T> = std::result::Result<T, DecompileError>;

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub instructions: usize,
    pub blocks: usize,
    pub values: usize,
    pub work: usize,
    pub text_bytes: usize,
    pub timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            instructions: 100_000,
            blocks: 16_384,
            values: 262_144,
            work: 4_000_000,
            text_bytes: 8 << 20,
            timeout: Duration::from_secs(2),
        }
    }
}

/// One budget per method, shared by all stages and optimization passes.
pub struct Budget {
    limits: Limits,
    started: Instant,
    remaining: usize,
    text: usize,
}

impl Budget {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            started: Instant::now(),
            remaining: limits.work,
            text: limits.text_bytes,
        }
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    pub fn spend(&mut self, units: usize) -> Result<()> {
        self.remaining = self
            .remaining
            .checked_sub(units)
            .ok_or(DecompileError::Limit("work"))?;
        if self.started.elapsed() >= self.limits.timeout {
            return Err(DecompileError::Limit("timeout"));
        }
        Ok(())
    }

    pub fn text(&mut self, bytes: usize) -> Result<()> {
        self.text = self
            .text
            .checked_sub(bytes)
            .ok_or(DecompileError::Limit("text"))?;
        Ok(())
    }
}

impl Default for Budget {
    fn default() -> Self {
        Self::new(Limits::default())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecompileResult {
    pub method_index: usize,
    pub name: String,
    pub source: String,
    pub warnings: Vec<String>,
}

pub trait Decompiler: Send + Sync {
    fn decompile(&self, ir: &MethodIr) -> Result<DecompileResult>;
}

pub trait MethodTransform: Send + Sync {
    fn transform(&self, ir: &mut MethodIr, budget: &mut Budget) -> Result<()>;
}
