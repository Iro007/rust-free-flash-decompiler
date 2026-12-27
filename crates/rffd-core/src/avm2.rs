use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

/// A single disassembled bytecode instruction (shared by AVM2 and AVM1).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Instruction {
    pub offset: usize,
    pub opcode: u8,
    pub mnemonic: String,
    pub operands: String,
}

/// Disassembly result for a single AVM2 method body or AVM1 action block.
///
/// Fault isolation guarantees that if disassembly fails mid-method, `error` is populated
/// alongside any instructions decoded prior to the fault, without aborting sibling methods.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MethodDisasm {
    pub method_index: usize,
    pub name: String,
    pub max_stack: u32,
    pub local_count: u32,
    pub instructions: Vec<Instruction>,
    pub error: Option<String>,
}

/// Escape ASCII/Unicode control characters (such as ANSI ESC `\x1b` or CR/LF)
/// so untrusted SWF identifiers cannot inject terminal escape sequences.
pub(crate) fn sanitize_terminal_text(input: &str) -> String {
    if !input.chars().any(char::is_control) {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch.is_control() {
            for esc in ch.escape_default() {
                out.push(esc);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

impl MethodDisasm {
    /// Format this method's P-code into human-readable, terminal-safe assembly text.
    pub fn to_pcode_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "; method #{} {} (max_stack={}, locals={})",
            self.method_index,
            sanitize_terminal_text(&self.name),
            self.max_stack,
            self.local_count
        );
        for ins in &self.instructions {
            let mnem = sanitize_terminal_text(&ins.mnemonic);
            if ins.operands.is_empty() {
                let _ = writeln!(out, "  {:04x}: {}", ins.offset, mnem);
            } else {
                let ops = sanitize_terminal_text(&ins.operands);
                let _ = writeln!(out, "  {:04x}: {} {}", ins.offset, mnem, ops);
            }
        }
        if let Some(err) = &self.error {
            let _ = writeln!(
                out,
                "  ; [rffd-error] method #{} fault isolated: {}",
                self.method_index,
                sanitize_terminal_text(err)
            );
        }
        out
    }
}

/// Disassembled AVM2 ABC block with per-method fault isolation.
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
    /// Format the full ABC block to P-code text.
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
            out.push_str(&method.to_pcode_text());
            out.push('\n');
        }
        out
    }

    pub fn error_count(&self) -> usize {
        usize::from(self.header_error.is_some())
            + self.methods.iter().filter(|m| m.error.is_some()).count()
    }
}

/// Safe, bounds-checked reader for ABC binary structures.
struct AbcReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> AbcReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn read_u8(&mut self) -> Result<u8, String> {
        let b = *self
            .data
            .get(self.pos)
            .ok_or_else(|| format!("unexpected EOF reading u8 at 0x{:x}", self.pos))?;
        self.pos += 1;
        Ok(b)
    }

    fn read_u16(&mut self) -> Result<u16, String> {
        let slice = self
            .data
            .get(self.pos..self.pos + 2)
            .ok_or_else(|| format!("unexpected EOF reading u16 at 0x{:x}", self.pos))?;
        self.pos += 2;
        Ok(u16::from_le_bytes([slice[0], slice[1]]))
    }

    fn read_s24(&mut self) -> Result<i32, String> {
        let slice = self
            .data
            .get(self.pos..self.pos + 3)
            .ok_or_else(|| format!("unexpected EOF reading s24 at 0x{:x}", self.pos))?;
        self.pos += 3;
        let raw = u32::from(slice[0]) | (u32::from(slice[1]) << 8) | (u32::from(slice[2]) << 16);
        let signed = ((raw << 8) as i32) >> 8;
        Ok(signed)
    }

    fn read_u32_var(&mut self) -> Result<u32, String> {
        let mut result: u32 = 0;
        for shift in (0..35).step_by(7) {
            let byte = self.read_u8()?;
            result |= u32::from(byte & 0x7f) << shift;
            if (byte & 0x80) == 0 {
                return Ok(result);
            }
        }
        Err(format!("invalid variable-length u32 at 0x{:x}", self.pos))
    }

    fn read_u30(&mut self) -> Result<u32, String> {
        self.read_u32_var().map(|v| v & 0x3fff_ffff)
    }

    fn read_s32_var(&mut self) -> Result<i32, String> {
        self.read_u32_var().map(|v| v as i32)
    }

    fn read_d64(&mut self) -> Result<f64, String> {
        let slice = self
            .data
            .get(self.pos..self.pos + 8)
            .ok_or_else(|| format!("unexpected EOF reading d64 at 0x{:x}", self.pos))?;
        self.pos += 8;
        Ok(f64::from_le_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ]))
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| format!("length overflow ({len}) at 0x{:x}", self.pos))?;
        let slice = self.data.get(self.pos..end).ok_or_else(|| {
            format!(
                "unexpected EOF reading {len} bytes at 0x{:x} (remaining {})",
                self.pos,
                self.remaining()
            )
        })?;
        self.pos = end;
        Ok(slice)
    }
}

#[derive(Default)]
struct ConstantPool {
    ints: Vec<i32>,
    uints: Vec<u32>,
    doubles: Vec<f64>,
    strings: Vec<String>,
    namespaces: Vec<String>,
    multinames: Vec<String>,
}

impl ConstantPool {
    fn string(&self, idx: u32) -> String {
        self.strings
            .get(idx as usize)
            .cloned()
            .unwrap_or_else(|| format!("<str#{idx}>"))
    }

    fn multiname(&self, idx: u32) -> String {
        self.multinames
            .get(idx as usize)
            .cloned()
            .unwrap_or_else(|| format!("<mn#{idx}>"))
    }

    fn int(&self, idx: u32) -> String {
        self.ints
            .get(idx as usize)
            .map_or_else(|| format!("<int#{idx}>"), ToString::to_string)
    }

    fn uint(&self, idx: u32) -> String {
        self.uints
            .get(idx as usize)
            .map_or_else(|| format!("<uint#{idx}>"), ToString::to_string)
    }

    fn double(&self, idx: u32) -> String {
        self.doubles
            .get(idx as usize)
            .map_or_else(|| format!("<dbl#{idx}>"), ToString::to_string)
    }

    fn namespace(&self, idx: u32) -> String {
        self.namespaces
            .get(idx as usize)
            .cloned()
            .unwrap_or_else(|| format!("<ns#{idx}>"))
    }
}

/// Disassemble a raw AVM2 ABC payload (the ABC bytes inside `DoAbc` or `DoAbc2`).
///
/// Never panics on malformed or truncated input; errors are captured per-method or in
/// `header_error`.
pub fn disassemble_abc(abc_bytes: &[u8], tag_name: &str) -> AbcDisasm {
    let mut out = AbcDisasm {
        tag_name: tag_name.to_string(),
        minor_version: 0,
        major_version: 0,
        class_count: 0,
        method_count: 0,
        methods: Vec::new(),
        header_error: None,
    };

    if let Err(err) = parse_and_disassemble_abc(abc_bytes, &mut out) {
        out.header_error = Some(err);
    }
    out
}

fn parse_and_disassemble_abc(abc_bytes: &[u8], out: &mut AbcDisasm) -> Result<(), String> {
    let mut r = AbcReader::new(abc_bytes);
    out.minor_version = r.read_u16()?;
    out.major_version = r.read_u16()?;

    let cpool = parse_constant_pool(&mut r)?;

    // Method infos
    let method_count = r.read_u30()? as usize;
    if method_count > 1_000_000 {
        return Err(format!("unreasonable method_count: {method_count}"));
    }
    out.method_count = method_count;
    let mut method_names = Vec::with_capacity(method_count.min(4096));
    for idx in 0..method_count {
        let param_count = r.read_u30()? as usize;
        let _return_type = r.read_u30()?;
        for _ in 0..param_count {
            let _param_type = r.read_u30()?;
        }
        let name_idx = r.read_u30()?;
        let flags = r.read_u8()?;
        // HAS_OPTIONAL = 0x08
        if (flags & 0x08) != 0 {
            let opt_count = r.read_u30()? as usize;
            for _ in 0..opt_count {
                let _val = r.read_u30()?;
                let _kind = r.read_u8()?;
            }
        }
        // HAS_PARAM_NAMES = 0x80
        if (flags & 0x80) != 0 {
            for _ in 0..param_count {
                let _pname = r.read_u30()?;
            }
        }
        let name = if name_idx == 0 {
            format!("method_{idx}")
        } else {
            cpool.string(name_idx)
        };
        method_names.push(name);
    }

    // Metadata
    let metadata_count = r.read_u30()? as usize;
    if metadata_count > 1_000_000 {
        return Err(format!("unreasonable metadata_count: {metadata_count}"));
    }
    for _ in 0..metadata_count {
        let _name = r.read_u30()?;
        let item_count = r.read_u30()? as usize;
        for _ in 0..item_count {
            let _key = r.read_u30()?;
            let _val = r.read_u30()?;
        }
    }

    // Instances & Classes
    let class_count = r.read_u30()? as usize;
    if class_count > 1_000_000 {
        return Err(format!("unreasonable class_count: {class_count}"));
    }
    out.class_count = class_count;
    for _ in 0..class_count {
        let _name = r.read_u30()?;
        let _super_name = r.read_u30()?;
        let flags = r.read_u8()?;
        // CONSTANT_ClassProtectedNs = 0x08
        if (flags & 0x08) != 0 {
            let _protected_ns = r.read_u30()?;
        }
        let intf_count = r.read_u30()? as usize;
        for _ in 0..intf_count {
            let _intf = r.read_u30()?;
        }
        let _iinit = r.read_u30()?;
        skip_traits(&mut r)?;
    }
    for _ in 0..class_count {
        let _cinit = r.read_u30()?;
        skip_traits(&mut r)?;
    }

    // Scripts
    let script_count = r.read_u30()? as usize;
    if script_count > 1_000_000 {
        return Err(format!("unreasonable script_count: {script_count}"));
    }
    for _ in 0..script_count {
        let _init = r.read_u30()?;
        skip_traits(&mut r)?;
    }

    // Method bodies — strict per-method error isolation
    let body_count = r.read_u30()? as usize;
    if body_count > 1_000_000 {
        return Err(format!("unreasonable method_body_count: {body_count}"));
    }

    for body_idx in 0..body_count {
        let method_idx = r.read_u30()? as usize;
        let max_stack = r.read_u30()?;
        let local_count = r.read_u30()?;
        let _init_scope_depth = r.read_u30()?;
        let _max_scope_depth = r.read_u30()?;
        let code_len = r.read_u30()? as usize;
        let code_bytes = r.read_bytes(code_len)?;

        // Exception handlers
        let exc_count = r.read_u30()? as usize;
        for _ in 0..exc_count {
            let _from = r.read_u30()?;
            let _to = r.read_u30()?;
            let _target = r.read_u30()?;
            let _exc_type = r.read_u30()?;
            let _var_name = r.read_u30()?;
        }
        skip_traits(&mut r)?;

        let name = method_names
            .get(method_idx)
            .cloned()
            .unwrap_or_else(|| format!("method_{method_idx}_body_{body_idx}"));

        // Disassemble method bytecode in isolation so a fault in one method never aborts others.
        let (instructions, error) = disassemble_avm2_code(code_bytes, &cpool);
        out.methods.push(MethodDisasm {
            method_index: method_idx,
            name,
            max_stack,
            local_count,
            instructions,
            error,
        });
    }

    Ok(())
}

fn parse_constant_pool(r: &mut AbcReader<'_>) -> Result<ConstantPool, String> {
    let mut pool = ConstantPool::default();

    // Ints (index 0 = 0)
    let int_count = r.read_u30()? as usize;
    pool.ints.push(0);
    for _ in 1..int_count {
        pool.ints.push(r.read_s32_var()?);
    }

    // Uints (index 0 = 0)
    let uint_count = r.read_u30()? as usize;
    pool.uints.push(0);
    for _ in 1..uint_count {
        pool.uints.push(r.read_u32_var()?);
    }

    // Doubles (index 0 = NaN)
    let double_count = r.read_u30()? as usize;
    pool.doubles.push(f64::NAN);
    for _ in 1..double_count {
        pool.doubles.push(r.read_d64()?);
    }

    // Strings (index 0 = "")
    let string_count = r.read_u30()? as usize;
    pool.strings.push(String::new());
    for _ in 1..string_count {
        let len = r.read_u30()? as usize;
        let bytes = r.read_bytes(len)?;
        pool.strings
            .push(String::from_utf8_lossy(bytes).into_owned());
    }

    // Namespaces (index 0 = "*")
    let ns_count = r.read_u30()? as usize;
    pool.namespaces.push("*".to_string());
    for _ in 1..ns_count {
        let _kind = r.read_u8()?;
        let name_idx = r.read_u30()?;
        pool.namespaces.push(pool.string(name_idx));
    }

    // Namespace sets (index 0 = empty)
    let ns_set_count = r.read_u30()? as usize;
    for _ in 1..ns_set_count {
        let count = r.read_u30()? as usize;
        for _ in 0..count {
            let _ns = r.read_u30()?;
        }
    }

    // Multinames (index 0 = "*")
    let mn_count = r.read_u30()? as usize;
    pool.multinames.push("*".to_string());
    for _ in 1..mn_count {
        let kind = r.read_u8()?;
        let display = match kind {
            // QName / QNameA
            0x07 | 0x0D => {
                let ns = r.read_u30()?;
                let name = r.read_u30()?;
                let ns_str = pool.namespace(ns);
                let name_str = pool.string(name);
                if ns_str.is_empty() || ns_str == "*" {
                    name_str
                } else {
                    format!("{ns_str}::{name_str}")
                }
            }
            // RTQName / RTQNameA
            0x0F | 0x10 => {
                let name = r.read_u30()?;
                format!("RTQName({})", pool.string(name))
            }
            // RTQNameL / RTQNameLA
            0x11 | 0x12 => "RTQNameL".to_string(),
            // Multiname / MultinameA
            0x09 | 0x0E => {
                let name = r.read_u30()?;
                let _ns_set = r.read_u30()?;
                pool.string(name)
            }
            // MultinameL / MultinameLA
            0x1B | 0x1C => {
                let _ns_set = r.read_u30()?;
                "MultinameL".to_string()
            }
            // TypeName (generic Vector.<T>)
            0x1D => {
                let base = r.read_u30()?;
                let count = r.read_u30()? as usize;
                let mut params = Vec::with_capacity(count);
                for _ in 0..count {
                    params.push(r.read_u30()?);
                }
                format!("TypeName(#{base}<{params:?}>)")
            }
            other => return Err(format!("unknown multiname kind 0x{other:02x}")),
        };
        pool.multinames.push(display);
    }

    Ok(pool)
}

fn skip_traits(r: &mut AbcReader<'_>) -> Result<(), String> {
    let trait_count = r.read_u30()? as usize;
    if trait_count > 1_000_000 {
        return Err(format!("unreasonable trait_count: {trait_count}"));
    }
    for _ in 0..trait_count {
        let _name = r.read_u30()?;
        let kind_and_attr = r.read_u8()?;
        let kind = kind_and_attr & 0x0f;
        let attr = kind_and_attr >> 4;
        match kind {
            // Slot (0) / Const (6)
            0 | 6 => {
                let _slot_id = r.read_u30()?;
                let _type_name = r.read_u30()?;
                let vindex = r.read_u30()?;
                if vindex != 0 {
                    let _vkind = r.read_u8()?;
                }
            }
            // Method (1) / Getter (2) / Setter (3)
            1..=3 => {
                let _disp_id = r.read_u30()?;
                let _method = r.read_u30()?;
            }
            // Class (4)
            4 => {
                let _slot_id = r.read_u30()?;
                let _classi = r.read_u30()?;
            }
            // Function (5)
            5 => {
                let _slot_id = r.read_u30()?;
                let _function = r.read_u30()?;
            }
            other => return Err(format!("unknown trait kind {other}")),
        }
        // ATTR_Metadata = 0x04
        if (attr & 0x04) != 0 {
            let meta_count = r.read_u30()? as usize;
            for _ in 0..meta_count {
                let _meta = r.read_u30()?;
            }
        }
    }
    Ok(())
}

/// Disassemble a single AVM2 method bytecode buffer with per-instruction fault isolation.
fn disassemble_avm2_code(code: &[u8], cpool: &ConstantPool) -> (Vec<Instruction>, Option<String>) {
    let mut r = AbcReader::new(code);
    let mut instructions = Vec::new();

    while r.remaining() > 0 {
        let offset = r.pos;
        let opcode = match r.read_u8() {
            Ok(op) => op,
            Err(e) => return (instructions, Some(e)),
        };

        let decoded: Result<(&'static str, String), String> = (|| match opcode {
            0x01 => Ok(("bkpt", String::new())),
            0x02 => Ok(("nop", String::new())),
            0x03 => Ok(("throw", String::new())),
            0x04 => Ok(("getsuper", cpool.multiname(r.read_u30()?))),
            0x05 => Ok(("setsuper", cpool.multiname(r.read_u30()?))),
            0x06 => Ok(("dxns", format!("{:?}", cpool.string(r.read_u30()?)))),
            0x07 => Ok(("dxnslate", String::new())),
            0x08 => Ok(("kill", format!("local_{}", r.read_u30()?))),
            0x09 => Ok(("label", String::new())),
            0x0C => Ok(("ifnlt", format_branch(r.pos + 3, r.read_s24()?))),
            0x0D => Ok(("ifnle", format_branch(r.pos + 3, r.read_s24()?))),
            0x0E => Ok(("ifngt", format_branch(r.pos + 3, r.read_s24()?))),
            0x0F => Ok(("ifnge", format_branch(r.pos + 3, r.read_s24()?))),
            0x10 => Ok(("jump", format_branch(r.pos + 3, r.read_s24()?))),
            0x11 => Ok(("iftrue", format_branch(r.pos + 3, r.read_s24()?))),
            0x12 => Ok(("iffalse", format_branch(r.pos + 3, r.read_s24()?))),
            0x13 => Ok(("ifeq", format_branch(r.pos + 3, r.read_s24()?))),
            0x14 => Ok(("ifne", format_branch(r.pos + 3, r.read_s24()?))),
            0x15 => Ok(("iflt", format_branch(r.pos + 3, r.read_s24()?))),
            0x16 => Ok(("ifle", format_branch(r.pos + 3, r.read_s24()?))),
            0x17 => Ok(("ifgt", format_branch(r.pos + 3, r.read_s24()?))),
            0x18 => Ok(("ifge", format_branch(r.pos + 3, r.read_s24()?))),
            0x19 => Ok(("ifstricteq", format_branch(r.pos + 3, r.read_s24()?))),
            0x1A => Ok(("ifstrictne", format_branch(r.pos + 3, r.read_s24()?))),
            0x1B => {
                let default_off = r.read_s24()?;
                let case_count = r.read_u30()? as usize;
                let mut targets = Vec::with_capacity(case_count.saturating_add(1).min(256));
                for _ in 0..=case_count {
                    targets.push(format_branch(offset, r.read_s24()?));
                }
                Ok((
                    "lookupswitch",
                    format!(
                        "default={} cases=[{}]",
                        format_branch(offset, default_off),
                        targets.join(", ")
                    ),
                ))
            }
            0x1C => Ok(("pushwith", String::new())),
            0x1D => Ok(("popscope", String::new())),
            0x1E => Ok(("nextname", String::new())),
            0x1F => Ok(("hasnext", String::new())),
            0x20 => Ok(("pushnull", String::new())),
            0x21 => Ok(("pushundefined", String::new())),
            0x23 => Ok(("nextvalue", String::new())),
            0x24 => Ok(("pushbyte", format!("{}", r.read_u8()? as i8))),
            0x25 => Ok(("pushshort", format!("{}", r.read_u30()? as i16))),
            0x26 => Ok(("pushtrue", String::new())),
            0x27 => Ok(("pushfalse", String::new())),
            0x28 => Ok(("pushnan", String::new())),
            0x29 => Ok(("pop", String::new())),
            0x2A => Ok(("dup", String::new())),
            0x2B => Ok(("swap", String::new())),
            0x2C => Ok(("pushstring", format!("{:?}", cpool.string(r.read_u30()?)))),
            0x2D => Ok(("pushint", cpool.int(r.read_u30()?))),
            0x2E => Ok(("pushuint", cpool.uint(r.read_u30()?))),
            0x2F => Ok(("pushdouble", cpool.double(r.read_u30()?))),
            0x30 => Ok(("pushscope", String::new())),
            0x31 => Ok(("pushnamespace", cpool.namespace(r.read_u30()?))),
            0x32 => {
                let obj = r.read_u30()?;
                let idx = r.read_u30()?;
                Ok(("hasnext2", format!("local_{obj}, local_{idx}")))
            }
            0x35 => Ok(("li8", String::new())),
            0x36 => Ok(("li16", String::new())),
            0x37 => Ok(("li32", String::new())),
            0x38 => Ok(("lf32", String::new())),
            0x39 => Ok(("lf64", String::new())),
            0x3A => Ok(("si8", String::new())),
            0x3B => Ok(("si16", String::new())),
            0x3C => Ok(("si32", String::new())),
            0x3D => Ok(("sf32", String::new())),
            0x3E => Ok(("sf64", String::new())),
            0x40 => Ok(("newfunction", format!("method#{}", r.read_u30()?))),
            0x41 => Ok(("call", format!("argc={}", r.read_u30()?))),
            0x42 => Ok(("construct", format!("argc={}", r.read_u30()?))),
            0x43 => {
                let disp = r.read_u30()?;
                let argc = r.read_u30()?;
                Ok(("callmethod", format!("disp={disp}, argc={argc}")))
            }
            0x44 => {
                let mid = r.read_u30()?;
                let argc = r.read_u30()?;
                Ok(("callstatic", format!("method#{mid}, argc={argc}")))
            }
            0x45 => {
                let mn = cpool.multiname(r.read_u30()?);
                let argc = r.read_u30()?;
                Ok(("callsuper", format!("{mn}, argc={argc}")))
            }
            0x46 => {
                let mn = cpool.multiname(r.read_u30()?);
                let argc = r.read_u30()?;
                Ok(("callproperty", format!("{mn}, argc={argc}")))
            }
            0x47 => Ok(("returnvoid", String::new())),
            0x48 => Ok(("returnvalue", String::new())),
            0x49 => Ok(("constructsuper", format!("argc={}", r.read_u30()?))),
            0x4A => {
                let mn = cpool.multiname(r.read_u30()?);
                let argc = r.read_u30()?;
                Ok(("constructprop", format!("{mn}, argc={argc}")))
            }
            0x4B => {
                let mn = cpool.multiname(r.read_u30()?);
                let argc = r.read_u30()?;
                Ok(("callsuperid", format!("{mn}, argc={argc}")))
            }
            0x4C => {
                let mn = cpool.multiname(r.read_u30()?);
                let argc = r.read_u30()?;
                Ok(("callproplex", format!("{mn}, argc={argc}")))
            }
            0x4D => {
                let mn = cpool.multiname(r.read_u30()?);
                let argc = r.read_u30()?;
                Ok(("callinterface", format!("{mn}, argc={argc}")))
            }
            0x4E => {
                let mn = cpool.multiname(r.read_u30()?);
                let argc = r.read_u30()?;
                Ok(("callsupervoid", format!("{mn}, argc={argc}")))
            }
            0x4F => {
                let mn = cpool.multiname(r.read_u30()?);
                let argc = r.read_u30()?;
                Ok(("callpropvoid", format!("{mn}, argc={argc}")))
            }
            0x50 => Ok(("sxi1", String::new())),
            0x51 => Ok(("sxi8", String::new())),
            0x52 => Ok(("sxi16", String::new())),
            0x53 => Ok(("applytype", format!("argc={}", r.read_u30()?))),
            0x55 => Ok(("newobject", format!("argc={}", r.read_u30()?))),
            0x56 => Ok(("newarray", format!("argc={}", r.read_u30()?))),
            0x57 => Ok(("newactivation", String::new())),
            0x58 => Ok(("newclass", format!("class#{}", r.read_u30()?))),
            0x59 => Ok(("getdescendants", cpool.multiname(r.read_u30()?))),
            0x5A => Ok(("newcatch", format!("exc#{}", r.read_u30()?))),
            0x5D => Ok(("findpropstrict", cpool.multiname(r.read_u30()?))),
            0x5E => Ok(("findproperty", cpool.multiname(r.read_u30()?))),
            0x5F => Ok(("finddef", cpool.multiname(r.read_u30()?))),
            0x60 => Ok(("getlex", cpool.multiname(r.read_u30()?))),
            0x61 => Ok(("setproperty", cpool.multiname(r.read_u30()?))),
            0x62 => Ok(("getlocal", format!("local_{}", r.read_u30()?))),
            0x63 => Ok(("setlocal", format!("local_{}", r.read_u30()?))),
            0x64 => Ok(("getglobalscope", String::new())),
            0x65 => Ok(("getscopeobject", format!("{}", r.read_u8()?))),
            0x66 => Ok(("getproperty", cpool.multiname(r.read_u30()?))),
            0x67 => Ok(("getouterscope", format!("{}", r.read_u30()?))),
            0x68 => Ok(("initproperty", cpool.multiname(r.read_u30()?))),
            0x69 => Ok(("setpropertylate", String::new())),
            0x6A => Ok(("deleteproperty", cpool.multiname(r.read_u30()?))),
            0x6B => Ok(("deletepropertylate", String::new())),
            0x6C => Ok(("getslot", format!("slot#{}", r.read_u30()?))),
            0x6D => Ok(("setslot", format!("slot#{}", r.read_u30()?))),
            0x6E => Ok(("getglobalslot", format!("slot#{}", r.read_u30()?))),
            0x6F => Ok(("setglobalslot", format!("slot#{}", r.read_u30()?))),
            0x70 => Ok(("convert_s", String::new())),
            0x71 => Ok(("esc_xelem", String::new())),
            0x72 => Ok(("esc_xattr", String::new())),
            0x73 => Ok(("convert_i", String::new())),
            0x74 => Ok(("convert_u", String::new())),
            0x75 => Ok(("convert_d", String::new())),
            0x76 => Ok(("convert_b", String::new())),
            0x77 => Ok(("convert_o", String::new())),
            0x78 => Ok(("checkfilter", String::new())),
            0x80 => Ok(("coerce", cpool.multiname(r.read_u30()?))),
            0x81 => Ok(("coerce_b", String::new())),
            0x82 => Ok(("coerce_a", String::new())),
            0x83 => Ok(("coerce_i", String::new())),
            0x84 => Ok(("coerce_d", String::new())),
            0x85 => Ok(("coerce_s", String::new())),
            0x86 => Ok(("astype", cpool.multiname(r.read_u30()?))),
            0x87 => Ok(("astypelate", String::new())),
            0x88 => Ok(("coerce_u", String::new())),
            0x89 => Ok(("coerce_o", String::new())),
            0x90 => Ok(("negate", String::new())),
            0x91 => Ok(("increment", String::new())),
            0x92 => Ok(("inclocal", format!("local_{}", r.read_u30()?))),
            0x93 => Ok(("decrement", String::new())),
            0x94 => Ok(("declocal", format!("local_{}", r.read_u30()?))),
            0x95 => Ok(("typeof", String::new())),
            0x96 => Ok(("not", String::new())),
            0x97 => Ok(("bitnot", String::new())),
            0xA0 => Ok(("add", String::new())),
            0xA1 => Ok(("subtract", String::new())),
            0xA2 => Ok(("multiply", String::new())),
            0xA3 => Ok(("divide", String::new())),
            0xA4 => Ok(("modulo", String::new())),
            0xA5 => Ok(("lshift", String::new())),
            0xA6 => Ok(("rshift", String::new())),
            0xA7 => Ok(("urshift", String::new())),
            0xA8 => Ok(("bitand", String::new())),
            0xA9 => Ok(("bitor", String::new())),
            0xAA => Ok(("bitxor", String::new())),
            0xAB => Ok(("equals", String::new())),
            0xAC => Ok(("strictequals", String::new())),
            0xAD => Ok(("lessthan", String::new())),
            0xAE => Ok(("lessequals", String::new())),
            0xAF => Ok(("greaterthan", String::new())),
            0xB0 => Ok(("greaterequals", String::new())),
            0xB1 => Ok(("instanceof", String::new())),
            0xB2 => Ok(("istype", cpool.multiname(r.read_u30()?))),
            0xB3 => Ok(("istypelate", String::new())),
            0xB4 => Ok(("in", String::new())),
            0xC0 => Ok(("increment_i", String::new())),
            0xC1 => Ok(("decrement_i", String::new())),
            0xC2 => Ok(("inclocal_i", format!("local_{}", r.read_u30()?))),
            0xC3 => Ok(("declocal_i", format!("local_{}", r.read_u30()?))),
            0xC4 => Ok(("negate_i", String::new())),
            0xC5 => Ok(("add_i", String::new())),
            0xC6 => Ok(("subtract_i", String::new())),
            0xC7 => Ok(("multiply_i", String::new())),
            0xD0 => Ok(("getlocal_0", String::new())),
            0xD1 => Ok(("getlocal_1", String::new())),
            0xD2 => Ok(("getlocal_2", String::new())),
            0xD3 => Ok(("getlocal_3", String::new())),
            0xD4 => Ok(("setlocal_0", String::new())),
            0xD5 => Ok(("setlocal_1", String::new())),
            0xD6 => Ok(("setlocal_2", String::new())),
            0xD7 => Ok(("setlocal_3", String::new())),
            0xEF => {
                let dtype = r.read_u8()?;
                let name = cpool.string(r.read_u30()?);
                let reg = r.read_u8()?;
                let _extra = r.read_u30()?;
                Ok(("debug", format!("type={dtype} name={name:?} reg={reg}")))
            }
            0xF0 => Ok(("debugline", format!("line={}", r.read_u30()?))),
            0xF1 => Ok(("debugfile", format!("{:?}", cpool.string(r.read_u30()?)))),
            0xF2 => Ok(("bkptline", format!("line={}", r.read_u30()?))),
            0xF3 => Ok(("timestamp", String::new())),
            other => Err(format!(
                "unknown/invalid AVM2 opcode 0x{other:02x} at offset 0x{offset:x}"
            )),
        })();

        match decoded {
            Ok((mnemonic, operands)) => instructions.push(Instruction {
                offset,
                opcode,
                mnemonic: mnemonic.to_string(),
                operands,
            }),
            Err(err) => return (instructions, Some(err)),
        }
    }

    (instructions, None)
}

fn format_branch(base_offset: usize, delta: i32) -> String {
    let target = (base_offset as i64).saturating_add(i64::from(delta));
    if target >= 0 {
        format!("-> 0x{target:04x} ({delta:+})")
    } else {
        format!("-> <invalid:{target}> ({delta:+})")
    }
}
