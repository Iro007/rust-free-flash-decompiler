use crate::{
    abc::{Abc, Body},
    opcode::decode,
};
use serde::{Deserialize, Serialize};
use std::fmt::Write;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Instruction {
    pub offset: usize,
    pub opcode: u8,
    pub mnemonic: String,
    pub operands: String,
}

/// A faulted method retains the instructions before the failing byte.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MethodDisasm {
    pub method_index: usize,
    pub name: String,
    pub max_stack: u32,
    pub local_count: u32,
    pub instructions: Vec<Instruction>,
    pub error: Option<String>,
}

pub fn sanitize_terminal_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch.is_control() || matches!(ch, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            out.extend(ch.escape_default());
        } else {
            out.push(ch);
        }
    }
    out
}

impl MethodDisasm {
    pub fn to_pcode_text(&self) -> String {
        let mut out = String::new();
        self.write_pcode(&mut out);
        out
    }

    fn write_pcode(&self, out: &mut String) {
        let _ = writeln!(
            out,
            "; method #{} {} (max_stack={}, locals={})",
            self.method_index,
            sanitize_terminal_text(&self.name),
            self.max_stack,
            self.local_count
        );
        for ins in &self.instructions {
            let _ = write!(
                out,
                "  {:04x}: {}",
                ins.offset,
                sanitize_terminal_text(&ins.mnemonic)
            );
            if !ins.operands.is_empty() {
                out.push(' ');
                out.push_str(&sanitize_terminal_text(&ins.operands));
            }
            out.push('\n');
        }
        if let Some(err) = &self.error {
            let _ = writeln!(
                out,
                "  ; [rffd-error] method #{} fault isolated: {}",
                self.method_index,
                sanitize_terminal_text(err)
            );
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AbcDisasm {
    pub tag_name: String,
    pub minor_version: u16,
    pub major_version: u16,
    pub class_count: usize,
    pub method_count: usize,
    pub methods: Vec<MethodDisasm>,
    pub header_error: Option<String>,
}

impl AbcDisasm {
    pub fn to_pcode_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "; === AVM2 ABC '{}' (v{}.{}, classes={}, methods={}) ===",
            sanitize_terminal_text(&self.tag_name),
            self.major_version,
            self.minor_version,
            self.class_count,
            self.method_count
        );
        if let Some(err) = &self.header_error {
            let _ = writeln!(
                out,
                "; [rffd-error] ABC structure fault: {}",
                sanitize_terminal_text(err)
            );
        }
        for method in &self.methods {
            method.write_pcode(&mut out);
            out.push('\n');
        }
        out
    }

    pub fn error_count(&self) -> usize {
        usize::from(self.header_error.is_some())
            + self.methods.iter().filter(|m| m.error.is_some()).count()
    }
}

fn body_name(abc: &Abc<'_>, body: &Body<'_>) -> String {
    abc.signatures
        .get(body.method)
        .and_then(|s| abc.pool.identifier(s.name).ok())
        .filter(|s| !s.is_empty())
        .map_or_else(|| format!("method_{}", body.method), str::to_owned)
}

fn read_body(
    abc: &Abc<'_>,
    body: &Body<'_>,
    result: &mut MethodDisasm,
    instructions_left: &mut usize,
    text_left: &mut usize,
) -> Result<(), String> {
    if abc.signatures.get(body.method).is_none() {
        return Err("method index out of bounds".into());
    }
    if !abc
        .body(body.method)
        .is_some_and(|other| std::ptr::eq(other, body))
    {
        return Err("duplicate method body".into());
    }
    let mut method_budget = 8usize << 20;
    for op in decode(body.code) {
        let op = op?;
        if result.instructions.len() >= 131_072 || *instructions_left == 0 || *text_left == 0 {
            return Err("disassembly resource limit exceeded".into());
        }
        let operands = op.operands(&abc.pool)?;
        let mnemonic = op.code.mnemonic().to_string();
        let len = operands.len() + mnemonic.len();
        method_budget = method_budget
            .checked_sub(len)
            .ok_or("method text limit exceeded")?;
        *text_left = text_left
            .checked_sub(len)
            .ok_or("ABC text limit exceeded")?;
        *instructions_left -= 1;
        result.instructions.push(Instruction {
            offset: op.offset,
            opcode: op.code as u8,
            mnemonic,
            operands,
        });
    }
    Ok(())
}

/// Decode each body separately, including complete bodies preceding a broken header.
pub fn disassemble_abc(abc_bytes: &[u8], tag_name: &str) -> AbcDisasm {
    let (abc, header_error) = Abc::parse_partial(abc_bytes);
    let mut instructions_left = 1_000_000;
    let mut text_left = 64usize << 20;
    let mut methods = Vec::with_capacity(abc.bodies.len());
    for body in &abc.bodies {
        let name = if text_left > 0 {
            body_name(&abc, body)
        } else {
            String::new()
        };
        text_left = text_left.saturating_sub(name.len());
        let mut method = MethodDisasm {
            method_index: body.method,
            name,
            max_stack: body.max_stack,
            local_count: body.local_count,
            instructions: vec![],
            error: None,
        };
        method.error = read_body(
            &abc,
            body,
            &mut method,
            &mut instructions_left,
            &mut text_left,
        )
        .err();
        methods.push(method);
    }
    AbcDisasm {
        tag_name: tag_name.into(),
        minor_version: abc.minor,
        major_version: abc.major,
        class_count: abc.classes.len(),
        method_count: abc.signatures.len(),
        methods,
        header_error,
    }
}
