use crate::avm2::{Instruction, MethodDisasm};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use swf::avm1::types::Action;

/// Disassembled AVM1 (ActionScript 1/2) block with fault isolation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Avm1Disasm {
    pub label: String,
    pub blocks: Vec<MethodDisasm>,
}

impl Avm1Disasm {
    pub fn to_pcode_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "; === AVM1 '{}' ===", self.label);
        for block in &self.blocks {
            out.push_str(&block.to_pcode_text());
            out.push('\n');
        }
        out
    }

    pub fn error_count(&self) -> usize {
        self.blocks.iter().filter(|b| b.error.is_some()).count()
    }
}

/// Disassemble a raw AVM1 bytecode slice (`DoAction`, `DoInitAction`, etc.).
///
/// Nested `DefineFunction` / `DefineFunction2` bodies are disassembled into separate
/// isolated [`MethodDisasm`] blocks so a malformed function body cannot abort the
/// enclosing script or sibling functions.
pub fn disassemble_avm1(bytes: &[u8], swf_version: u8, label: &str) -> Avm1Disasm {
    let mut blocks = Vec::new();
    let mut next_id = 0usize;
    disassemble_block(bytes, swf_version, label.to_string(), &mut next_id, &mut blocks);
    Avm1Disasm {
        label: label.to_string(),
        blocks,
    }
}

fn disassemble_block(
    bytes: &[u8],
    swf_version: u8,
    name: String,
    next_id: &mut usize,
    out_blocks: &mut Vec<MethodDisasm>,
) {
    let block_id = *next_id;
    *next_id += 1;

    let mut reader = swf::avm1::read::Reader::new(bytes, swf_version);
    let mut instructions = Vec::new();
    let mut nested_functions: Vec<(String, &[u8])> = Vec::new();
    let mut error = None;

    let total_len = bytes.len();
    while !reader.get_ref().is_empty() {
        let offset = total_len.saturating_sub(reader.get_ref().len());
        let opcode = reader.get_ref().first().copied().unwrap_or(0);

        match reader.read_action() {
            Ok(Action::End) => {
                instructions.push(Instruction {
                    offset,
                    opcode,
                    mnemonic: "End".to_string(),
                    operands: String::new(),
                });
                break;
            }
            Ok(action) => {
                // Collect nested functions for isolated disassembly.
                match &action {
                    Action::DefineFunction(func) => {
                        let fn_name = func.name.to_str_lossy(swf::UTF_8).into_owned();
                        let display = if fn_name.is_empty() {
                            format!("{name}::anon_{offset:04x}")
                        } else {
                            format!("{name}::{fn_name}")
                        };
                        nested_functions.push((display, func.actions));
                    }
                    Action::DefineFunction2(func) => {
                        let fn_name = func.name.to_str_lossy(swf::UTF_8).into_owned();
                        let display = if fn_name.is_empty() {
                            format!("{name}::anon2_{offset:04x}")
                        } else {
                            format!("{name}::{fn_name}")
                        };
                        nested_functions.push((display, func.actions));
                    }
                    _ => {}
                }

                let (mnemonic, operands) = format_avm1_action(&action);
                instructions.push(Instruction {
                    offset,
                    opcode,
                    mnemonic,
                    operands,
                });
            }
            Err(err) => {
                error = Some(format!("AVM1 parse error at 0x{offset:x}: {err}"));
                break;
            }
        }
    }

    out_blocks.push(MethodDisasm {
        method_index: block_id,
        name,
        max_stack: 0,
        local_count: 0,
        instructions,
        error,
    });

    for (fn_name, fn_bytes) in nested_functions {
        disassemble_block(fn_bytes, swf_version, fn_name, next_id, out_blocks);
    }
}

fn format_avm1_action(action: &Action<'_>) -> (String, String) {
    match action {
        Action::End => ("End".to_string(), String::new()),
        Action::Play => ("Play".to_string(), String::new()),
        Action::Stop => ("Stop".to_string(), String::new()),
        Action::NextFrame => ("NextFrame".to_string(), String::new()),
        Action::PreviousFrame => ("PreviousFrame".to_string(), String::new()),
        Action::Trace => ("Trace".to_string(), String::new()),
        Action::Pop => ("Pop".to_string(), String::new()),
        Action::Add => ("Add".to_string(), String::new()),
        Action::Add2 => ("Add2".to_string(), String::new()),
        Action::Subtract => ("Subtract".to_string(), String::new()),
        Action::Multiply => ("Multiply".to_string(), String::new()),
        Action::Divide => ("Divide".to_string(), String::new()),
        Action::GetVariable => ("GetVariable".to_string(), String::new()),
        Action::SetVariable => ("SetVariable".to_string(), String::new()),
        Action::GetMember => ("GetMember".to_string(), String::new()),
        Action::SetMember => ("SetMember".to_string(), String::new()),
        Action::CallFunction => ("CallFunction".to_string(), String::new()),
        Action::CallMethod => ("CallMethod".to_string(), String::new()),
        Action::Return => ("Return".to_string(), String::new()),
        Action::Jump(j) => ("Jump".to_string(), format!("{:+}", j.offset)),
        Action::If(i) => ("If".to_string(), format!("{:+}", i.offset)),
        Action::GotoFrame(g) => ("GotoFrame".to_string(), format!("frame={}", g.frame)),
        Action::Push(p) => {
            let vals: Vec<String> = p.values.iter().map(|v| format!("{v:?}")).collect();
            ("Push".to_string(), vals.join(", "))
        }
        Action::ConstantPool(cp) => {
            let items: Vec<String> = cp
                .strings
                .iter()
                .map(|s| format!("{:?}", s.to_str_lossy(swf::UTF_8)))
                .collect();
            ("ConstantPool".to_string(), format!("[{}]", items.join(", ")))
        }
        Action::DefineFunction(f) => {
            let fname = f.name.to_str_lossy(swf::UTF_8);
            let params: Vec<String> = f
                .params
                .iter()
                .map(|p| p.to_str_lossy(swf::UTF_8).into_owned())
                .collect();
            (
                "DefineFunction".to_string(),
                format!(
                    "{fname}({}) [{} bytes]",
                    params.join(", "),
                    f.actions.len()
                ),
            )
        }
        Action::DefineFunction2(f) => {
            let fname = f.name.to_str_lossy(swf::UTF_8);
            let params: Vec<String> = f
                .params
                .iter()
                .map(|p| p.name.to_str_lossy(swf::UTF_8).into_owned())
                .collect();
            (
                "DefineFunction2".to_string(),
                format!(
                    "{fname}({}) [{} bytes]",
                    params.join(", "),
                    f.actions.len()
                ),
            )
        }
        other => {
            let dbg = format!("{other:?}");
            match dbg.split_once(['(', '{', ' ']) {
                Some((head, rest)) => (head.to_string(), rest.trim().to_string()),
                None => (dbg, String::new()),
            }
        }
    }
}
