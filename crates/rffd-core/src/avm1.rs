use crate::avm2::{Instruction, MethodDisasm};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fmt::Write as _;
use swf::avm1::types::{Action, CatchVar};

/// Maximum nesting depth for recursive AVM1 blocks (`DefineFunction`, `With`, `Try`)
/// to prevent stack or queue exhaustion on adversarial SWFs.
pub const MAX_AVM1_NESTING_DEPTH: usize = 128;
const MAX_BLOCKS: usize = 32_768;
const MAX_INSTRUCTIONS: usize = 500_000;

// The original name is retained in the defining instruction. Never copy
// unbounded names into every descendant's display path.
fn block_label(name: String) -> String {
    if name.len() <= 256 {
        return name;
    }
    format!("…{}", &name[name.ceil_char_boundary(name.len() - 253)..])
}

/// Disassembled AVM1 (ActionScript 1/2) block with fault isolation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Avm1Disasm {
    pub label: String,
    pub blocks: Vec<MethodDisasm>,
}

impl Avm1Disasm {
    pub fn to_pcode_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "; === AVM1 '{}' ===",
            crate::avm2::sanitize_terminal_text(&self.label)
        );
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
/// Nested `DefineFunction`, `DefineFunction2`, `With`, and `Try` bodies are disassembled
/// iteratively using a bounded-depth worklist into separate isolated [`MethodDisasm`] blocks
/// so a malformed or deeply nested block cannot overflow the stack or abort sibling blocks.
pub fn disassemble_avm1(bytes: &[u8], swf_version: u8, label: &str) -> Avm1Disasm {
    let mut blocks = Vec::new();
    let mut next_id = 0usize;
    let mut queue: VecDeque<(String, &[u8], usize)> = VecDeque::new();
    queue.push_back((block_label(label.to_string()), bytes, 0));
    let mut remaining = MAX_INSTRUCTIONS;
    let mut text_budget = 32usize * 1024 * 1024;

    while let Some((name, slice, depth)) = queue.pop_front() {
        let block_id = next_id;
        next_id += 1;

        if depth > MAX_AVM1_NESTING_DEPTH {
            blocks.push(MethodDisasm {
                method_index: block_id,
                name,
                max_stack: 0,
                local_count: 0,
                instructions: Vec::new(),
                error: Some(format!(
                    "AVM1 nesting depth exceeded limit ({MAX_AVM1_NESTING_DEPTH})"
                )),
            });
            continue;
        }

        let mut reader = swf::avm1::read::Reader::new(slice, swf_version);
        let mut instructions = Vec::new();
        let mut error = None;

        let total_len = slice.len();
        while !reader.get_ref().is_empty() {
            if remaining == 0 || text_budget == 0 || next_id + queue.len() > MAX_BLOCKS - 3 {
                error = Some("AVM1 disassembly resource limit exceeded".into());
                break;
            }
            remaining -= 1;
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
                    match &action {
                        Action::DefineFunction(func) => {
                            let fn_name = func.name.to_str_lossy(swf::UTF_8).into_owned();
                            let display = if fn_name.is_empty() {
                                format!("{name}::anon_{offset:04x}")
                            } else {
                                format!("{name}::{fn_name}")
                            };
                            queue.push_back((block_label(display), func.actions, depth + 1));
                        }
                        Action::DefineFunction2(func) => {
                            let fn_name = func.name.to_str_lossy(swf::UTF_8).into_owned();
                            let display = if fn_name.is_empty() {
                                format!("{name}::anon2_{offset:04x}")
                            } else {
                                format!("{name}::{fn_name}")
                            };
                            queue.push_back((block_label(display), func.actions, depth + 1));
                        }
                        Action::With(w) => {
                            queue.push_back((
                                block_label(format!("{name}::with_{offset:04x}")),
                                w.actions,
                                depth + 1,
                            ));
                        }
                        Action::Try(t) => {
                            queue.push_back((
                                block_label(format!("{name}::try_{offset:04x}")),
                                t.try_body,
                                depth + 1,
                            ));
                            if let Some((catch_var, catch_bytes)) = &t.catch_body {
                                let target = format_catch_var(catch_var);
                                queue.push_back((
                                    block_label(format!("{name}::catch_{offset:04x}({target})")),
                                    catch_bytes,
                                    depth + 1,
                                ));
                            }
                            if let Some(finally_bytes) = t.finally_body {
                                queue.push_back((
                                    block_label(format!("{name}::finally_{offset:04x}")),
                                    finally_bytes,
                                    depth + 1,
                                ));
                            }
                        }
                        _ => {}
                    }

                    let (mnemonic, operands) = format_avm1_action(&action);
                    text_budget = text_budget.saturating_sub(mnemonic.len() + operands.len());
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

        blocks.push(MethodDisasm {
            method_index: block_id,
            name,
            max_stack: 0,
            local_count: 0,
            instructions,
            error,
        });
    }

    Avm1Disasm {
        label: label.to_string(),
        blocks,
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
            (
                "ConstantPool".to_string(),
                format!("[{}]", items.join(", ")),
            )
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
                format!("{fname}({}) [{} bytes]", params.join(", "), f.actions.len()),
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
                format!("{fname}({}) [{} bytes]", params.join(", "), f.actions.len()),
            )
        }
        Action::With(w) => ("With".to_string(), format!("[{} bytes]", w.actions.len())),
        Action::Try(t) => {
            let catch_desc = match &t.catch_body {
                Some((catch_var, body)) => {
                    format!("{} [{} bytes]", format_catch_var(catch_var), body.len())
                }
                None => "none".to_string(),
            };
            (
                "Try".to_string(),
                format!(
                    "try=[{} bytes] catch={catch_desc} finally={}",
                    t.try_body.len(),
                    t.finally_body.map_or(0, <[u8]>::len)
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

fn format_catch_var(catch_var: &CatchVar<'_>) -> String {
    match catch_var {
        CatchVar::Var(name) => format!("var={:?}", name.to_str_lossy(swf::UTF_8)),
        CatchVar::Register(reg) => format!("reg={reg}"),
    }
}

/// Format a `DefineButton2` action's trigger conditions and optional key press code.
pub fn format_button_action_trigger(action: &swf::ButtonAction<'_>) -> String {
    let flags = action.conditions - swf::ButtonActionCondition::KEY_PRESS;
    match action.key_press() {
        Some(key) if flags.is_empty() => format!("KEY_PRESS(key={key})"),
        Some(key) => format!("{flags:?} | KEY_PRESS(key={key})"),
        None => format!("{flags:?}"),
    }
}

/// Format a `PlaceObject` clip action's event flags and optional key code.
pub fn format_clip_action_trigger(action: &swf::ClipAction<'_>) -> String {
    match action.key_code {
        Some(key) => format!("{:?} key={key:?}", action.events),
        None => format!("{:?}", action.events),
    }
}
