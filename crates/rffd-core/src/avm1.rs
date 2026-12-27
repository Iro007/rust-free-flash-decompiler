use crate::avm2::{Instruction, MethodDisasm, sanitize_terminal_text};
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, fmt::Write, ops::Range};
use swf::{
    SwfStr,
    avm1::types::{Action, CatchVar, Value},
};

pub const MAX_AVM1_NESTING_DEPTH: usize = 128;
const MAX_BLOCKS: usize = 32_768;
const MAX_INSTRUCTIONS: usize = 500_000;

#[derive(Debug)]
pub struct ActionOp<'a> {
    pub offset: usize,
    pub end: usize,
    pub opcode: u8,
    pub action: Action<'a>,
    /// Direct child block indices in definition order: try, catch, finally.
    pub children: Range<usize>,
}

#[derive(Debug)]
pub struct ActionBlock<'a> {
    pub id: usize,
    pub name: String,
    pub code: &'a [u8],
    /// Parent block and defining instruction index.
    pub parent: Option<(usize, usize)>,
    /// Nearest constant pool in lexical scope at definition time.
    pub pool: Option<(usize, usize)>,
    pub ops: Vec<ActionOp<'a>>,
    pub error: Option<String>,
}

struct Pending<'a> {
    name: String,
    code: &'a [u8],
    parent: Option<(usize, usize)>,
    pool: Option<(usize, usize)>,
    depth: usize,
}

fn block_label(name: String) -> String {
    if name.len() <= 256 {
        return name;
    }
    format!("…{}", &name[name.ceil_char_boundary(name.len() - 253)..])
}

fn u16_at(data: &[u8], at: usize) -> Result<usize, String> {
    let raw = data
        .get(at..)
        .and_then(<[u8]>::first_chunk::<2>)
        .ok_or("truncated action length")?;
    Ok(usize::from(u16::from_le_bytes(*raw)))
}

// Nested actions omit sub-blocks from their record length. Limit the upstream
// reader to the exact record so strings cannot consume the following action.
fn read_op(bytes: &[u8], version: u8) -> Result<(Action<'_>, usize), String> {
    let opcode = bytes[0];
    let mut size = 1;
    if opcode >= 0x80 {
        let len = u16_at(bytes, 1)?;
        size = 3 + len;
        let header = bytes.get(3..size).ok_or("truncated action record")?;
        match opcode {
            0x88 => {
                let count = u16_at(header, 0)?;
                if header[2..].iter().filter(|&&b| b == 0).count() != count {
                    return Err("invalid AVM1 constant pool count".into());
                }
            }
            0x8e | 0x9b => {
                let pos = header
                    .iter()
                    .position(|&b| b == 0)
                    .ok_or("unterminated function name")?
                    + 1;
                let n = u16_at(header, pos)?;
                if n > len.saturating_sub(pos + 4) {
                    return Err("truncated function parameters".into());
                }
                size += u16_at(header, len.saturating_sub(2))?;
            }
            0x8f => {
                size += u16_at(header, 1)? + u16_at(header, 3)? + u16_at(header, 5)?;
            }
            0x94 => size += u16_at(header, 0)?,
            0x99 | 0x9d if len != 2 => return Err("invalid branch length".into()),
            _ => {}
        }
    }
    let record = bytes.get(..size).ok_or("truncated nested block")?;
    let mut reader = swf::avm1::read::Reader::new(record, version);
    let action = reader.read_action().map_err(|e| e.to_string())?;
    if !reader.get_ref().is_empty() {
        return Err("invalid action size".into());
    }
    Ok((action, size))
}

/// A breadth-first index of actions. Child faults do not discard the rest of
/// the parent block, and no recursion depends on file-controlled nesting.
pub fn action_blocks<'a>(bytes: &'a [u8], version: u8, label: &str) -> Vec<ActionBlock<'a>> {
    let encoding = SwfStr::encoding_for_version(version);
    let mut pending = VecDeque::from([Pending {
        name: block_label(label.into()),
        code: bytes,
        parent: None,
        pool: None,
        depth: 0,
    }]);
    let mut blocks = Vec::new();
    let mut remaining = MAX_INSTRUCTIONS;
    let mut data_budget = 32usize << 20;
    while let Some(Pending {
        name,
        code,
        parent,
        pool,
        depth,
    }) = pending.pop_front()
    {
        let id = blocks.len();
        let mut block = ActionBlock {
            id,
            name,
            code,
            parent,
            pool,
            ops: vec![],
            error: None,
        };
        let mut active_pool = pool;
        let mut offset = 0;
        if depth > MAX_AVM1_NESTING_DEPTH {
            block.error = Some(format!(
                "AVM1 nesting depth exceeded limit ({MAX_AVM1_NESTING_DEPTH})"
            ));
        }
        while offset < code.len() && block.error.is_none() {
            let first_child = id + 1 + pending.len();
            if remaining == 0 || data_budget == 0 || first_child > MAX_BLOCKS - 3 {
                block.error = Some("AVM1 disassembly resource limit exceeded".into());
                break;
            }
            let (action, size) = match read_op(&code[offset..], version) {
                Ok(pair) => pair,
                Err(e) => {
                    block.error = Some(format!("AVM1 parse error at 0x{offset:x}: {e}"));
                    break;
                }
            };
            let opcode = code[offset];
            remaining -= 1;
            let declared = if opcode < 0x80 {
                1
            } else {
                3 + u16_at(code, offset + 1).unwrap_or(0)
            };
            data_budget = data_budget.saturating_sub(declared);
            let mut child = |suffix: String, data| {
                pending.push_back(Pending {
                    name: block_label(format!("{}::{suffix}", block.name)),
                    code: data,
                    depth: depth + 1,
                    parent: Some((id, block.ops.len())),
                    pool: active_pool,
                });
            };
            match &action {
                Action::ConstantPool(_) => active_pool = Some((id, block.ops.len())),
                Action::DefineFunction(f) => {
                    let name = f.name.to_str_lossy(encoding);
                    child(
                        if name.is_empty() {
                            format!("anon_{offset:04x}")
                        } else {
                            name.into_owned()
                        },
                        f.actions,
                    );
                }
                Action::DefineFunction2(f) => {
                    let name = f.name.to_str_lossy(encoding);
                    child(
                        if name.is_empty() {
                            format!("anon2_{offset:04x}")
                        } else {
                            name.into_owned()
                        },
                        f.actions,
                    );
                }
                Action::With(w) => child(format!("with_{offset:04x}"), w.actions),
                Action::Try(t) => {
                    child(format!("try_{offset:04x}"), t.try_body);
                    if let Some((var, data)) = &t.catch_body {
                        child(
                            format!("catch_{offset:04x}({})", catch_var(var, version)),
                            *data,
                        );
                    }
                    if let Some(data) = t.finally_body {
                        child(format!("finally_{offset:04x}"), data);
                    }
                }
                Action::Unknown(a) => {
                    block.error = Some(format!(
                        "unknown AVM1 action 0x{:02x} at 0x{offset:x}",
                        a.opcode
                    ))
                }
                _ => {}
            }
            let end = offset + size;
            block.ops.push(ActionOp {
                offset,
                end,
                opcode,
                action,
                children: first_child..id + 1 + pending.len(),
            });
            offset = end;
            if opcode == 0 {
                break;
            }
        }
        blocks.push(block);
    }
    blocks
}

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
            sanitize_terminal_text(&self.label)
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

pub fn disassemble_avm1(bytes: &[u8], version: u8, label: &str) -> Avm1Disasm {
    let mut text_budget = 32usize << 20;
    let blocks = action_blocks(bytes, version, label)
        .into_iter()
        .map(|block| {
            let mut instructions = Vec::new();
            let mut error = block.error;
            for op in block.ops {
                let (mnemonic, operands) = format_op(&op, version);
                let Some(next) = text_budget.checked_sub(mnemonic.len() + operands.len()) else {
                    error = Some("AVM1 text limit exceeded".into());
                    break;
                };
                text_budget = next;
                instructions.push(Instruction {
                    offset: op.offset,
                    opcode: op.opcode,
                    mnemonic,
                    operands,
                });
            }
            MethodDisasm {
                method_index: block.id,
                name: block.name,
                max_stack: 0,
                local_count: 0,
                instructions,
                error,
            }
        })
        .collect();
    Avm1Disasm {
        label: label.into(),
        blocks,
    }
}

fn format_op(op: &ActionOp<'_>, version: u8) -> (String, String) {
    let encoding = SwfStr::encoding_for_version(version);
    let branch = |delta: i16| match op.end.checked_add_signed(isize::from(delta)) {
        Some(target) => format!("-> 0x{target:04x} ({delta:+})"),
        None => format!("-> <invalid> ({delta:+})"),
    };
    let (name, args) = match &op.action {
        Action::Jump(j) => ("Jump", branch(j.offset)),
        Action::If(i) => ("If", branch(i.offset)),
        Action::GotoFrame(g) => ("GotoFrame", format!("frame={}", g.frame)),
        Action::Push(p) => {
            let values: Vec<_> = p
                .values
                .iter()
                .map(|value| match value {
                    Value::Str(s) => format!("{:?}", s.to_str_lossy(encoding)),
                    Value::Register(r) => format!("register_{r}"),
                    Value::ConstantPool(i) => format!("constant#{i}"),
                    other => format!("{other:?}"),
                })
                .collect();
            ("Push", values.join(", "))
        }
        Action::ConstantPool(cp) => {
            let items: Vec<_> = cp
                .strings
                .iter()
                .map(|s| format!("{:?}", s.to_str_lossy(encoding)))
                .collect();
            ("ConstantPool", format!("[{}]", items.join(", ")))
        }
        Action::StoreRegister(s) => ("StoreRegister", format!("register_{}", s.register)),
        Action::DefineFunction(f) => {
            let params: Vec<_> = f.params.iter().map(|s| s.to_str_lossy(encoding)).collect();
            (
                "DefineFunction",
                format!(
                    "{}({}) [{} bytes]",
                    f.name.to_str_lossy(encoding),
                    params.join(", "),
                    f.actions.len()
                ),
            )
        }
        Action::DefineFunction2(f) => {
            let params: Vec<_> = f
                .params
                .iter()
                .map(|p| {
                    let name = p.name.to_str_lossy(encoding);
                    match p.register_index {
                        Some(reg) => format!("register_{reg}:{name}"),
                        None => name.into_owned(),
                    }
                })
                .collect();
            (
                "DefineFunction2",
                format!(
                    "{}({}) [{} bytes] registers={} flags={:?}",
                    f.name.to_str_lossy(encoding),
                    params.join(", "),
                    f.actions.len(),
                    f.register_count,
                    f.flags
                ),
            )
        }
        Action::With(w) => ("With", format!("[{} bytes]", w.actions.len())),
        Action::Try(t) => {
            let catch = t.catch_body.as_ref().map_or_else(
                || "none".into(),
                |(v, data)| format!("{} [{} bytes]", catch_var(v, version), data.len()),
            );
            (
                "Try",
                format!(
                    "try=[{} bytes] catch={catch} finally={}",
                    t.try_body.len(),
                    t.finally_body.map_or(0, <[u8]>::len)
                ),
            )
        }
        Action::Unknown(a) => (
            "Unknown",
            format!("0x{:02x} [{} bytes]", a.opcode, a.data.len()),
        ),
        other => {
            let dbg = format!("{other:?}");
            return match dbg.split_once('(') {
                Some((head, rest)) => (head.into(), rest.strip_suffix(')').unwrap_or(rest).into()),
                None => (dbg, String::new()),
            };
        }
    };
    (name.into(), args)
}

fn catch_var(var: &CatchVar<'_>, version: u8) -> String {
    match var {
        CatchVar::Var(name) => format!(
            "var={:?}",
            name.to_str_lossy(SwfStr::encoding_for_version(version))
        ),
        CatchVar::Register(reg) => format!("reg={reg}"),
    }
}

pub fn format_button_action_trigger(action: &swf::ButtonAction<'_>) -> String {
    let flags = action.conditions - swf::ButtonActionCondition::KEY_PRESS;
    match action.key_press() {
        Some(key) if flags.is_empty() => format!("KEY_PRESS(key={key})"),
        Some(key) => format!("{flags:?} | KEY_PRESS(key={key})"),
        None => format!("{flags:?}"),
    }
}

pub fn format_clip_action_trigger(action: &swf::ClipAction<'_>) -> String {
    match action.key_code {
        Some(key) => format!("{:?} key={key:?}", action.events),
        None => format!("{:?}", action.events),
    }
}
