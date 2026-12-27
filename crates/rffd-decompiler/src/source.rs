use crate::{
    ActionScript, Budget, DecompileError, Limits, MethodIr, MethodTransform, Result,
    emit::indented, expr::Bindings, identifier, lift_avm1, source_abc,
};
use rffd_core::{Script, Vm, avm1::action_blocks};
use serde::Serialize;
use swf::{SwfStr, avm1::types::Action};

#[derive(Default)]
pub struct SourceOptions<'a> {
    pub limits: Limits,
    pub transform: Option<&'a dyn MethodTransform>,
}

#[derive(Debug, Serialize)]
pub struct SourceFile {
    pub name: String,
    pub source: String,
}

#[derive(Debug, Serialize)]
pub struct Diagnostic {
    pub method: Option<usize>,
    pub error: bool,
    pub message: String,
}

#[derive(Debug, Default, Serialize)]
pub struct SourceReport {
    pub files: Vec<SourceFile>,
    pub methods: usize,
    pub diagnostics: Vec<Diagnostic>,
    pub errors: usize,
}

impl SourceReport {
    pub(crate) fn note(&mut self, method: Option<usize>, error: bool, message: &str) {
        self.errors += usize::from(error);
        if self.diagnostics.len() < 4096 {
            self.diagnostics.push(Diagnostic {
                method,
                error,
                message: clean(message),
            });
        }
    }

    pub(crate) fn stub(&mut self, method: Option<usize>, error: impl ToString) -> String {
        let message = clean(&error.to_string());
        self.note(method, true, &message);
        let label = method.map_or_else(|| "script".into(), |i| format!("method #{i}"));
        format!("// [rffd-error] {label}: {message}\nthrow new Error(\"Unrecovered {label}\");\n")
    }
}

fn clean(message: &str) -> String {
    message
        .chars()
        .take(512)
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

impl SourceOptions<'_> {
    pub fn decompile(&self, script: &Script<'_>) -> SourceReport {
        let mut report = SourceReport::default();
        let result = match script.vm {
            Vm::Avm1 => self.actions(script, &mut report),
            Vm::Avm2 => source_abc::recover(script.data, self, &mut report),
        };
        if let Err(e) = result {
            let source = report.stub(None, e);
            report.files.push(SourceFile {
                name: "incomplete".into(),
                source,
            });
        }
        report
    }

    pub(crate) fn emit(
        &self,
        ir: &mut MethodIr,
        vm: Vm,
        bindings: &Bindings,
        budget: &mut Budget,
        report: &mut SourceReport,
    ) -> Result<String> {
        if let Some(pass) = self.transform {
            pass.transform(ir, budget)?;
        }
        let result = ActionScript { vm }.emit(ir, bindings, budget)?;
        for warning in &result.warnings {
            report.note(Some(ir.method_index), false, warning);
        }
        Ok(result.source)
    }

    fn actions(&self, script: &Script<'_>, report: &mut SourceReport) -> Result<()> {
        let blocks = action_blocks(script.data, script.version, &script.stem);
        let mut bindings = Bindings::default();
        let encoding = SwfStr::encoding_for_version(script.version);
        let spelling = |s: &SwfStr| identifier(&s.to_str_lossy(encoding));
        let mut remaining = 64usize << 20;
        // Children follow parents in the breadth-first action index.
        for block in blocks.iter().rev() {
            report.methods += 1;
            let mut budget = Budget::new(self.limits);
            let mut source = lift_avm1(&blocks, block.id, script.version, &mut budget)
                .and_then(|mut ir| self.emit(&mut ir, Vm::Avm1, &bindings, &mut budget, report))
                .unwrap_or_else(|e| report.stub(Some(block.id), e));
            for op in &block.ops {
                for child in op.children.clone() {
                    bindings.nested.remove(&child);
                }
            }
            if let Some((parent, at)) = block.parent {
                let definition = &blocks[parent].ops[at].action;
                let func = match definition {
                    Action::DefineFunction(f) => Some((
                        f.name,
                        f.params.iter().map(|p| spelling(p)).collect::<Vec<_>>(),
                    )),
                    Action::DefineFunction2(f) => {
                        Some((f.name, f.params.iter().map(|p| spelling(p.name)).collect()))
                    }
                    _ => None,
                };
                if let Some((name, params)) = func {
                    let label = if name.is_empty() {
                        String::new()
                    } else {
                        format!(" {}", spelling(name))
                    };
                    source = format!(
                        "function{label}({}) {{\n{}}}",
                        params.join(", "),
                        indented(&source)
                    );
                }
            }
            remaining = remaining
                .checked_sub(source.len())
                .ok_or(DecompileError::Limit("AVM1 source size"))?;
            bindings.nested.insert(block.id, source);
        }
        let mut source = bindings.nested.remove(&0).unwrap_or_default();
        if let Some(trigger) = &script.trigger {
            source = format!("// on {}\n{source}", clean(trigger));
        }
        report.files.push(SourceFile {
            name: identifier(&script.stem),
            source,
        });
        Ok(())
    }
}
