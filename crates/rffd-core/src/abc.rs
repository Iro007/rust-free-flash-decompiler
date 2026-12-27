//! Indexed ABC metadata. Pool indices and method code slices stay unresolved until used.
use std::borrow::Cow;

const MAX_POOL: usize = 1 << 20;
const MAX_ITEMS: usize = 1 << 18;
const MAX_TABLE_BYTES: usize = 128 << 20;
const MAX_NAME_BYTES: usize = 4096;

type Result<T> = std::result::Result<T, String>;

pub(crate) struct Reader<'a> {
    bytes: &'a [u8],
    pub pos: usize,
    budget: usize,
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            pos: 0,
            budget: MAX_TABLE_BYTES,
        }
    }

    pub fn remaining(&self) -> usize {
        self.bytes.len() - self.pos
    }

    pub fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        if len > self.remaining() {
            return Err(format!(
                "truncated ABC at 0x{:x}: need {len} bytes",
                self.pos
            ));
        }
        let bytes = &self.bytes[self.pos..self.pos + len];
        self.pos += len;
        Ok(bytes)
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?
            .try_into()
            .map_err(|_| "invalid ABC field length".into())
    }

    pub fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    pub fn s24(&mut self) -> Result<i32> {
        let [a, b, c] = self.array()?;
        Ok(i32::from_le_bytes([
            a,
            b,
            c,
            if c & 128 == 0 { 0 } else { 255 },
        ]))
    }

    pub(crate) fn varint(&mut self) -> Result<u32> {
        let mut value = 0;
        for shift in (0..35).step_by(7) {
            let b = self.byte()?;
            if shift == 28 && b & 0xf0 != 0 {
                return Err(format!("oversized U32 at 0x{:x}", self.pos - 1));
            }
            value |= u32::from(b & 127) << shift;
            if b < 128 {
                return Ok(value);
            }
        }
        Err("invalid variable integer".into())
    }

    pub fn u30(&mut self) -> Result<u32> {
        let n = self.varint()?;
        if n >> 30 != 0 {
            return Err(format!("oversized U30 at 0x{:x}", self.pos));
        }
        Ok(n)
    }

    fn count<T>(&mut self, limit: usize, min: usize, pool: bool) -> Result<usize> {
        let n = (self.u30()? as usize).saturating_sub(usize::from(pool));
        if n > limit || n > self.remaining() / min {
            return Err(format!("invalid entry count {n} at 0x{:x}", self.pos));
        }
        self.budget = self
            .budget
            .checked_sub(n.saturating_mul(size_of::<T>()))
            .ok_or("ABC metadata budget exceeded")?;
        Ok(n)
    }

    fn list<T>(&mut self, min: usize, read: impl FnMut(&mut Self) -> Result<T>) -> Result<Vec<T>> {
        let n = self.count::<T>(MAX_ITEMS, min, false)?;
        self.elements(n, read)
    }

    fn elements<T>(
        &mut self,
        n: usize,
        mut read: impl FnMut(&mut Self) -> Result<T>,
    ) -> Result<Vec<T>> {
        let mut entries = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            entries.push(read(self)?);
        }
        Ok(entries)
    }

    fn pool<T>(
        &mut self,
        zero: T,
        min: usize,
        mut read: impl FnMut(&mut Self) -> Result<T>,
    ) -> Result<Vec<T>> {
        let n = self.count::<T>(MAX_POOL, min, true)?;
        let mut entries = Vec::with_capacity((n + 1).min(1024));
        entries.push(zero);
        for _ in 0..n {
            entries.push(read(self)?);
        }
        Ok(entries)
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Namespace {
    pub kind: u8,
    pub name: u32,
}

#[derive(Debug, Default)]
pub enum Multiname {
    #[default]
    Any,
    Qualified {
        ns: u32,
        name: u32,
        attribute: bool,
    },
    Set {
        set: u32,
        name: Option<u32>,
        attribute: bool,
    },
    Runtime {
        name: Option<u32>,
        attribute: bool,
    },
    Generic {
        base: u32,
        params: Vec<u32>,
    },
}

impl Multiname {
    fn read(r: &mut Reader<'_>) -> Result<Self> {
        let kind = r.byte()?;
        Ok(match kind {
            0x07 | 0x0d => Self::Qualified {
                ns: r.u30()?,
                name: r.u30()?,
                attribute: kind == 0x0d,
            },
            0x09 | 0x0e => {
                let name = Some(r.u30()?);
                Self::Set {
                    name,
                    set: r.u30()?,
                    attribute: kind == 0x0e,
                }
            }
            0x1b | 0x1c => Self::Set {
                name: None,
                set: r.u30()?,
                attribute: kind == 0x1c,
            },
            0x0f | 0x10 => Self::Runtime {
                name: Some(r.u30()?),
                attribute: kind == 0x10,
            },
            0x11 | 0x12 => Self::Runtime {
                name: None,
                attribute: kind == 0x12,
            },
            0x1d => {
                let base = r.u30()?;
                let n = r.count::<u32>(256, 1, false)?;
                Self::Generic {
                    base,
                    params: r.elements(n, Reader::u30)?,
                }
            }
            _ => return Err(format!("unknown multiname kind 0x{kind:02x}")),
        })
    }

    pub fn is_attribute(&self) -> bool {
        matches!(
            self,
            Self::Qualified {
                attribute: true,
                ..
            } | Self::Runtime {
                attribute: true,
                ..
            } | Self::Set {
                attribute: true,
                ..
            }
        )
    }

    pub fn runtime_parts(&self) -> usize {
        match self {
            Self::Runtime { name: None, .. } => 2,
            Self::Runtime { .. } | Self::Set { name: None, .. } => 1,
            _ => 0,
        }
    }
}

#[derive(Debug, Default)]
pub struct Pool<'a> {
    pub ints: Vec<i32>,
    pub uints: Vec<u32>,
    pub doubles: Vec<f64>,
    pub strings: Vec<Cow<'a, str>>,
    pub namespaces: Vec<Namespace>,
    pub namespace_sets: Vec<Vec<u32>>,
    pub names: Vec<Multiname>,
}

impl<'a> Pool<'a> {
    fn read(r: &mut Reader<'a>) -> Result<Self> {
        Ok(Self {
            ints: r.pool(0, 1, |r| Ok(r.varint()? as i32))?,
            uints: r.pool(0, 1, Reader::varint)?,
            doubles: r.pool(f64::NAN, 8, |r| Ok(f64::from_le_bytes(r.array()?)))?,
            strings: r.pool(Cow::Borrowed(""), 1, |r| {
                let len = r.u30()? as usize;
                if len > 16 << 20 {
                    return Err("ABC string exceeds size limit".into());
                }
                let text = String::from_utf8_lossy(r.take(len)?);
                if let Cow::Owned(s) = &text {
                    r.budget = r
                        .budget
                        .checked_sub(s.len())
                        .ok_or("ABC string budget exceeded")?;
                }
                Ok(text)
            })?,
            namespaces: r.pool(Namespace::default(), 2, |r| {
                Ok(Namespace {
                    kind: r.byte()?,
                    name: r.u30()?,
                })
            })?,
            namespace_sets: r.pool(vec![], 1, |r| r.list(1, Reader::u30))?,
            names: r.pool(Multiname::Any, 1, Multiname::read)?,
        })
    }

    pub fn string(&self, index: u32) -> Result<&str> {
        self.strings
            .get(index as usize)
            .map(AsRef::as_ref)
            .ok_or_else(|| format!("invalid string #{index}"))
    }

    pub fn identifier(&self, index: u32) -> Result<&str> {
        let s = self.string(index)?;
        if s.len() > MAX_NAME_BYTES {
            return Err("identifier exceeds size limit".into());
        }
        Ok(s)
    }

    pub fn multiname(&self, index: u32) -> Result<&Multiname> {
        self.names
            .get(index as usize)
            .ok_or_else(|| format!("invalid multiname #{index}"))
    }

    pub fn namespace(&self, index: u32) -> Result<&str> {
        let ns = self
            .namespaces
            .get(index as usize)
            .ok_or_else(|| format!("invalid namespace #{index}"))?;
        self.identifier(ns.name)
    }

    pub fn namespace_kind(&self, index: u32) -> Option<u8> {
        let Multiname::Qualified { ns, .. } = self.names.get(index as usize)? else {
            return None;
        };
        self.namespaces.get(*ns as usize).map(|v| v.kind)
    }

    /// Separates the package from the local name without splitting user strings.
    pub fn parts(&self, index: u32) -> Result<(&str, &str)> {
        let (ns, local) = match self.multiname(index)? {
            Multiname::Qualified { ns, name, .. } => (self.namespace(*ns)?, Some(*name)),
            Multiname::Set { name, .. } | Multiname::Runtime { name, .. } => ("", *name),
            _ => ("", None),
        };
        Ok((
            ns,
            match local {
                Some(i) if i != 0 => self.identifier(i)?,
                _ => "*",
            },
        ))
    }

    pub fn name(&self, index: u32) -> Result<String> {
        let mut out = String::new();
        self.append_name(index, &mut out, 0)?;
        Ok(out)
    }

    fn append_name(&self, index: u32, out: &mut String, depth: usize) -> Result<()> {
        if depth > 16 || out.len() > MAX_NAME_BYTES {
            return Err("multiname expansion limit exceeded".into());
        }
        let mn = self.multiname(index)?;
        if mn.is_attribute() {
            out.push('@');
        }
        match mn {
            Multiname::Generic { base, params } => {
                self.append_name(*base, out, depth + 1)?;
                out.push_str(".<");
                for (i, param) in params.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    self.append_name(*param, out, depth + 1)?;
                }
                out.push('>');
            }
            Multiname::Set { name: None, .. } => out.push_str("MultinameL"),
            Multiname::Runtime { name: None, .. } => out.push_str("RTQNameL"),
            Multiname::Runtime { name: Some(i), .. } => {
                out.push_str("RTQName(");
                out.push_str(self.identifier(*i)?);
                out.push(')');
            }
            _ => {
                let (ns, name) = self.parts(index)?;
                if !ns.is_empty() {
                    out.push_str(ns);
                    out.push_str("::");
                }
                out.push_str(name);
            }
        }
        Ok(())
    }

    pub fn literal(&self, constant: Constant) -> Result<String> {
        let i = constant.index as usize;
        Ok(match constant.kind {
            0 => "undefined".into(),
            1 => serde_json::to_string(self.string(constant.index)?).map_err(|e| e.to_string())?,
            3 => self.ints.get(i).ok_or("invalid int index")?.to_string(),
            4 => self.uints.get(i).ok_or("invalid uint index")?.to_string(),
            6 => match *self.doubles.get(i).ok_or("invalid double index")? {
                f64::INFINITY => "Infinity".into(),
                f64::NEG_INFINITY => "-Infinity".into(),
                n => n.to_string(),
            },
            10 => "false".into(),
            11 => "true".into(),
            12 => "null".into(),
            5 | 8 | 0x16..=0x1a => self.namespace(constant.index)?.into(),
            kind => return Err(format!("invalid constant kind {kind}")),
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Constant {
    pub index: u32,
    pub kind: u8,
}

#[derive(Debug)]
pub struct Signature {
    pub name: u32,
    pub flags: u8,
    pub return_type: u32,
    pub param_types: Vec<u32>,
    pub param_names: Vec<u32>,
    pub optional: Vec<Constant>,
}

impl Signature {
    fn read(r: &mut Reader<'_>) -> Result<Self> {
        let n = r.count::<u32>(65_535, 1, false)?;
        let return_type = r.u30()?;
        let param_types = r.elements(n, Reader::u30)?;
        let name = r.u30()?;
        let flags = r.byte()?;
        let optional = if flags & 8 != 0 {
            let count = r.count::<Constant>(n, 2, false)?;
            r.elements(count, |r| {
                Ok(Constant {
                    index: r.u30()?,
                    kind: r.byte()?,
                })
            })?
        } else {
            vec![]
        };
        let param_names = if flags & 128 != 0 {
            r.budget = r
                .budget
                .checked_sub(n * 4)
                .ok_or("ABC parameter budget exceeded")?;
            r.elements(n, Reader::u30)?
        } else {
            vec![]
        };
        Ok(Self {
            name,
            flags,
            return_type,
            param_types,
            param_names,
            optional,
        })
    }
}

#[derive(Debug)]
pub struct Metadata {
    pub name: u32,
    pub items: Vec<(u32, u32)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MethodKind {
    Method,
    Getter,
    Setter,
    Function,
}

#[derive(Debug)]
pub enum TraitKind {
    Slot {
        ty: u32,
        constant: bool,
        value: Option<Constant>,
    },
    Method {
        index: usize,
        kind: MethodKind,
    },
    Class(usize),
}

#[derive(Debug)]
pub struct Trait {
    pub name: u32,
    pub slot: u32,
    pub kind: TraitKind,
    pub is_override: bool,
    pub is_final: bool,
    pub metadata: Vec<u32>,
}

impl Trait {
    fn read(r: &mut Reader<'_>) -> Result<Self> {
        let name = r.u30()?;
        let flags = r.byte()?;
        let slot = r.u30()?;
        let arg = r.u30()?;
        let kind = match flags & 15 {
            0 | 6 => {
                let index = r.u30()?;
                let value = if index == 0 {
                    None
                } else {
                    Some(Constant {
                        index,
                        kind: r.byte()?,
                    })
                };
                TraitKind::Slot {
                    ty: arg,
                    constant: flags & 15 == 6,
                    value,
                }
            }
            1..=3 | 5 => TraitKind::Method {
                index: arg as usize,
                kind: match flags & 15 {
                    2 => MethodKind::Getter,
                    3 => MethodKind::Setter,
                    5 => MethodKind::Function,
                    _ => MethodKind::Method,
                },
            },
            4 => TraitKind::Class(arg as usize),
            other => return Err(format!("unknown ABC trait {other}")),
        };
        let metadata = if flags & 64 != 0 {
            r.list(1, Reader::u30)?
        } else {
            vec![]
        };
        Ok(Self {
            name,
            slot,
            kind,
            is_override: flags & 32 != 0,
            is_final: flags & 16 != 0,
            metadata,
        })
    }
}

#[derive(Debug, Default)]
pub struct Scope {
    pub initializer: usize,
    pub traits: Vec<Trait>,
}

impl Scope {
    fn read(r: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            initializer: r.u30()? as usize,
            traits: r.list(4, Trait::read)?,
        })
    }
}

#[derive(Debug)]
pub struct Class {
    pub name: u32,
    pub base: u32,
    pub flags: u8,
    pub protected_ns: Option<u32>,
    pub interfaces: Vec<u32>,
    pub instance: Scope,
    pub statics: Scope,
}

#[derive(Debug, Clone, Copy)]
pub struct Exception {
    pub from: usize,
    pub to: usize,
    pub target: usize,
    pub ty: u32,
    pub name: u32,
}

#[derive(Debug)]
pub struct Body<'a> {
    pub method: usize,
    pub max_stack: u32,
    pub local_count: u32,
    pub init_scope: u32,
    pub max_scope: u32,
    pub code: &'a [u8],
    pub code_offset: usize,
    pub length_offset: usize,
    pub exceptions: Vec<Exception>,
    pub traits: Vec<Trait>,
}

impl<'a> Body<'a> {
    fn read(r: &mut Reader<'a>, has_var: bool) -> Result<Self> {
        let method = r.u30()? as usize;
        let max_stack = r.u30()?;
        let local_count = r.u30()?;
        let init_scope = r.u30()?;
        let max_scope = r.u30()?;
        let length_offset = r.pos;
        let len = r.u30()? as usize;
        let code_offset = r.pos;
        let code = r.take(len)?;
        let exceptions = r.list(4, |r| {
            Ok(Exception {
                from: r.u30()? as usize,
                to: r.u30()? as usize,
                target: r.u30()? as usize,
                ty: r.u30()?,
                name: if has_var { r.u30()? } else { 0 },
            })
        })?;
        let traits = r.list(4, Trait::read)?;
        Ok(Self {
            method,
            max_stack,
            local_count,
            init_scope,
            max_scope,
            code,
            code_offset,
            length_offset,
            exceptions,
            traits,
        })
    }
}

#[derive(Debug, Default)]
pub struct Abc<'a> {
    pub minor: u16,
    pub major: u16,
    pub pool: Pool<'a>,
    pub signatures: Vec<Signature>,
    pub metadata: Vec<Metadata>,
    pub classes: Vec<Class>,
    pub scripts: Vec<Scope>,
    pub bodies: Vec<Body<'a>>,
    body_map: Vec<Option<usize>>,
}

impl<'a> Abc<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self> {
        let mut abc = Self::default();
        abc.read(bytes)?;
        Ok(abc)
    }

    /// Retain all complete bodies before an unrecoverable framing error.
    pub fn parse_partial(bytes: &'a [u8]) -> (Self, Option<String>) {
        let mut abc = Self::default();
        let error = abc.read(bytes).err();
        (abc, error)
    }

    pub fn body(&self, method: usize) -> Option<&Body<'a>> {
        self.bodies.get((*self.body_map.get(method)?)?)
    }

    fn read(&mut self, bytes: &'a [u8]) -> Result<()> {
        let mut r = Reader::new(bytes);
        self.minor = u16::from_le_bytes(r.array()?);
        self.major = u16::from_le_bytes(r.array()?);
        self.pool = Pool::read(&mut r)?;
        self.signatures = r.list(4, Signature::read)?;
        self.metadata = r.list(2, |r| {
            let name = r.u30()?;
            let n = r.count::<(u32, u32)>(MAX_ITEMS, 2, false)?;
            let mut items = r.elements(n, |r| Ok((r.u30()?, 0)))?;
            for item in &mut items {
                item.1 = r.u30()?;
            }
            Ok(Metadata { name, items })
        })?;
        self.classes = r.list(8, |r| {
            let name = r.u30()?;
            let base = r.u30()?;
            let flags = r.byte()?;
            let protected_ns = if flags & 8 != 0 { Some(r.u30()?) } else { None };
            let interfaces = r.list(1, Reader::u30)?;
            let instance = Scope::read(r)?;
            Ok(Class {
                name,
                base,
                flags,
                protected_ns,
                interfaces,
                instance,
                statics: Scope::default(),
            })
        })?;
        for class in &mut self.classes {
            class.statics = Scope::read(&mut r)?;
        }
        self.scripts = r.list(2, Scope::read)?;
        self.body_map.resize(self.signatures.len(), None);
        let count = r.count::<Body<'a>>(MAX_ITEMS, 1, false)?;
        for _ in 0..count {
            let body = Body::read(&mut r, (self.major, self.minor) > (46, 15))?;
            if let Some(entry) = self.body_map.get_mut(body.method) {
                entry.get_or_insert(self.bodies.len());
            }
            self.bodies.push(body);
        }
        if r.remaining() != 0 {
            return Err(format!("{} trailing ABC bytes", r.remaining()));
        }
        Ok(())
    }
}
