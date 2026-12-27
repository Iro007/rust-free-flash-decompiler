//! Typed AVM2 instructions. The disassembler and the IR lifter use the same
//! decoder; presentation strings never have to be parsed to recover operands.
use crate::abc::{Constant, Pool, Reader};
use std::fmt::Write;

#[derive(Clone, Copy)]
pub(crate) enum Form {
    None,
    Byte,
    Short,
    Scope,
    Line,
    Name,
    String,
    Int,
    Uint,
    Double,
    Namespace,
    Local,
    Locals,
    Slot,
    Args,
    Method,
    Class,
    Catch,
    NameArgs,
    MethodArgs,
    DispatchArgs,
    Branch,
    Table,
    Debug,
}

macro_rules! codes {
    ($($value:literal $variant:ident $text:literal $form:ident;)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[repr(u8)]
        pub enum Code {
            $($variant = $value,)*
        }
        impl Code {
            pub fn from_byte(byte: u8) -> Option<Self> {
                Some(match byte {
                    $($value => Self::$variant,)*
                    _ => return None,
                })
            }
            pub fn mnemonic(self) -> &'static str {
                match self { $(Self::$variant => $text,)* }
            }
            pub(crate) fn form(self) -> Form {
                match self { $(Self::$variant => Form::$form,)* }
            }
        }
    }
}

codes! {
    0x01 Bkpt "bkpt" None;
    0x02 Nop "nop" None;
    0x03 Throw "throw" None;
    0x04 GetSuper "getsuper" Name;
    0x05 SetSuper "setsuper" Name;
    0x06 Dxns "dxns" String;
    0x07 DxnsLate "dxnslate" None;
    0x08 Kill "kill" Local;
    0x09 Label "label" None;
    0x0c IfNlt "ifnlt" Branch;
    0x0d IfNle "ifnle" Branch;
    0x0e IfNgt "ifngt" Branch;
    0x0f IfNge "ifnge" Branch;
    0x10 Jump "jump" Branch;
    0x11 IfTrue "iftrue" Branch;
    0x12 IfFalse "iffalse" Branch;
    0x13 IfEq "ifeq" Branch;
    0x14 IfNe "ifne" Branch;
    0x15 IfLt "iflt" Branch;
    0x16 IfLe "ifle" Branch;
    0x17 IfGt "ifgt" Branch;
    0x18 IfGe "ifge" Branch;
    0x19 IfStrictEq "ifstricteq" Branch;
    0x1a IfStrictNe "ifstrictne" Branch;
    0x1b LookupSwitch "lookupswitch" Table;
    0x1c PushWith "pushwith" None;
    0x1d PopScope "popscope" None;
    0x1e NextName "nextname" None;
    0x1f HasNext "hasnext" None;
    0x20 PushNull "pushnull" None;
    0x21 PushUndefined "pushundefined" None;
    0x23 NextValue "nextvalue" None;
    0x24 PushByte "pushbyte" Byte;
    0x25 PushShort "pushshort" Short;
    0x26 PushTrue "pushtrue" None;
    0x27 PushFalse "pushfalse" None;
    0x28 PushNaN "pushnan" None;
    0x29 Pop "pop" None;
    0x2a Dup "dup" None;
    0x2b Swap "swap" None;
    0x2c PushString "pushstring" String;
    0x2d PushInt "pushint" Int;
    0x2e PushUint "pushuint" Uint;
    0x2f PushDouble "pushdouble" Double;
    0x30 PushScope "pushscope" None;
    0x31 PushNamespace "pushnamespace" Namespace;
    0x32 HasNext2 "hasnext2" Locals;
    0x35 Li8 "li8" None;
    0x36 Li16 "li16" None;
    0x37 Li32 "li32" None;
    0x38 Lf32 "lf32" None;
    0x39 Lf64 "lf64" None;
    0x3a Si8 "si8" None;
    0x3b Si16 "si16" None;
    0x3c Si32 "si32" None;
    0x3d Sf32 "sf32" None;
    0x3e Sf64 "sf64" None;
    0x40 NewFunction "newfunction" Method;
    0x41 Call "call" Args;
    0x42 Construct "construct" Args;
    0x43 CallMethod "callmethod" DispatchArgs;
    0x44 CallStatic "callstatic" MethodArgs;
    0x45 CallSuper "callsuper" NameArgs;
    0x46 CallProperty "callproperty" NameArgs;
    0x47 ReturnVoid "returnvoid" None;
    0x48 ReturnValue "returnvalue" None;
    0x49 ConstructSuper "constructsuper" Args;
    0x4a ConstructProp "constructprop" NameArgs;
    0x4c CallPropLex "callproplex" NameArgs;
    0x4e CallSuperVoid "callsupervoid" NameArgs;
    0x4f CallPropVoid "callpropvoid" NameArgs;
    0x50 Sxi1 "sxi1" None;
    0x51 Sxi8 "sxi8" None;
    0x52 Sxi16 "sxi16" None;
    0x53 ApplyType "applytype" Args;
    0x55 NewObject "newobject" Args;
    0x56 NewArray "newarray" Args;
    0x57 NewActivation "newactivation" None;
    0x58 NewClass "newclass" Class;
    0x59 GetDescendants "getdescendants" Name;
    0x5a NewCatch "newcatch" Catch;
    0x5d FindPropStrict "findpropstrict" Name;
    0x5e FindProperty "findproperty" Name;
    0x5f FindDef "finddef" Name;
    0x60 GetLex "getlex" Name;
    0x61 SetProperty "setproperty" Name;
    0x62 GetLocal "getlocal" Local;
    0x63 SetLocal "setlocal" Local;
    0x64 GetGlobalScope "getglobalscope" None;
    0x65 GetScopeObject "getscopeobject" Scope;
    0x66 GetProperty "getproperty" Name;
    0x67 GetOuterScope "getouterscope" Scope;
    0x68 InitProperty "initproperty" Name;
    0x69 SetPropertyLate "setpropertylate" None;
    0x6a DeleteProperty "deleteproperty" Name;
    0x6b DeletePropertyLate "deletepropertylate" None;
    0x6c GetSlot "getslot" Slot;
    0x6d SetSlot "setslot" Slot;
    0x6e GetGlobalSlot "getglobalslot" Slot;
    0x6f SetGlobalSlot "setglobalslot" Slot;
    0x70 ConvertS "convert_s" None;
    0x71 EscXElem "esc_xelem" None;
    0x72 EscXAttr "esc_xattr" None;
    0x73 ConvertI "convert_i" None;
    0x74 ConvertU "convert_u" None;
    0x75 ConvertD "convert_d" None;
    0x76 ConvertB "convert_b" None;
    0x77 ConvertO "convert_o" None;
    0x78 CheckFilter "checkfilter" None;
    0x80 Coerce "coerce" Name;
    0x81 CoerceB "coerce_b" None;
    0x82 CoerceA "coerce_a" None;
    0x83 CoerceI "coerce_i" None;
    0x84 CoerceD "coerce_d" None;
    0x85 CoerceS "coerce_s" None;
    0x86 AsType "astype" Name;
    0x87 AsTypeLate "astypelate" None;
    0x88 CoerceU "coerce_u" None;
    0x89 CoerceO "coerce_o" None;
    0x90 Negate "negate" None;
    0x91 Increment "increment" None;
    0x92 IncLocal "inclocal" Local;
    0x93 Decrement "decrement" None;
    0x94 DecLocal "declocal" Local;
    0x95 TypeOf "typeof" None;
    0x96 Not "not" None;
    0x97 BitNot "bitnot" None;
    0xa0 Add "add" None;
    0xa1 Subtract "subtract" None;
    0xa2 Multiply "multiply" None;
    0xa3 Divide "divide" None;
    0xa4 Modulo "modulo" None;
    0xa5 LShift "lshift" None;
    0xa6 RShift "rshift" None;
    0xa7 URShift "urshift" None;
    0xa8 BitAnd "bitand" None;
    0xa9 BitOr "bitor" None;
    0xaa BitXor "bitxor" None;
    0xab Equals "equals" None;
    0xac StrictEquals "strictequals" None;
    0xad LessThan "lessthan" None;
    0xae LessEquals "lessequals" None;
    0xaf GreaterThan "greaterthan" None;
    0xb0 GreaterEquals "greaterequals" None;
    0xb1 InstanceOf "instanceof" None;
    0xb2 IsType "istype" Name;
    0xb3 IsTypeLate "istypelate" None;
    0xb4 In "in" None;
    0xc0 IncrementI "increment_i" None;
    0xc1 DecrementI "decrement_i" None;
    0xc2 IncLocalI "inclocal_i" Local;
    0xc3 DecLocalI "declocal_i" Local;
    0xc4 NegateI "negate_i" None;
    0xc5 AddI "add_i" None;
    0xc6 SubtractI "subtract_i" None;
    0xc7 MultiplyI "multiply_i" None;
    0xd0 GetLocal0 "getlocal_0" None;
    0xd1 GetLocal1 "getlocal_1" None;
    0xd2 GetLocal2 "getlocal_2" None;
    0xd3 GetLocal3 "getlocal_3" None;
    0xd4 SetLocal0 "setlocal_0" None;
    0xd5 SetLocal1 "setlocal_1" None;
    0xd6 SetLocal2 "setlocal_2" None;
    0xd7 SetLocal3 "setlocal_3" None;
    0xef Debug "debug" Debug;
    0xf0 DebugLine "debugline" Line;
    0xf1 DebugFile "debugfile" String;
    0xf2 BkptLine "bkptline" Line;
    0xf3 Timestamp "timestamp" None;
}

#[derive(Debug)]
pub struct Op {
    pub offset: usize,
    pub end: usize,
    pub code: Code,
    pub a: u32,
    pub b: u32,
    pub cases: Box<[i32]>,
}

impl Op {
    fn read(r: &mut Reader<'_>) -> Result<Self, String> {
        let offset = r.pos;
        let byte = r.byte()?;
        let code = Code::from_byte(byte).ok_or_else(|| {
            format!("unknown/invalid AVM2 opcode 0x{byte:02x} at offset 0x{offset:x}")
        })?;
        let mut b = 0;
        let mut cases = Box::<[i32]>::default();
        let a = match code.form() {
            Form::None => match byte {
                0xd0..=0xd7 => u32::from(byte & 3),
                _ => 0,
            },
            Form::Byte => i32::from(r.byte()? as i8) as u32,
            Form::Short => i32::from(r.varint()? as i16) as u32,
            Form::Scope if code == Code::GetScopeObject => u32::from(r.byte()?),
            Form::Branch => r.s24()? as u32,
            Form::Table => {
                let default = r.s24()?;
                let count = r.u30()? as usize + 1;
                if count > 65_536 || count > r.remaining() / 3 {
                    return Err("invalid lookupswitch case count".into());
                }
                cases = (0..count).map(|_| r.s24()).collect::<Result<_, _>>()?;
                default as u32
            }
            Form::NameArgs | Form::MethodArgs | Form::DispatchArgs | Form::Locals => {
                let first = r.u30()?;
                b = r.u30()?;
                first
            }
            Form::Debug => {
                let kind = r.byte()?;
                let name = r.u30()?;
                b = (u32::from(kind) << 8) | u32::from(r.byte()?);
                r.u30()?;
                name
            }
            _ => r.u30()?,
        };
        Ok(Self {
            offset,
            end: r.pos,
            code,
            a,
            b,
            cases,
        })
    }

    pub fn is_branch(&self) -> bool {
        matches!(self.code.form(), Form::Branch)
    }

    pub fn target(&self) -> Option<usize> {
        let base = if self.code == Code::LookupSwitch {
            self.offset
        } else {
            self.end
        };
        base.checked_add_signed(self.a as i32 as isize)
    }

    pub fn operands(&self, pool: &Pool<'_>) -> Result<String, String> {
        let (a, b) = (self.a, self.b);
        let literal = |kind| pool.literal(Constant { index: a, kind });
        Ok(match self.code.form() {
            Form::None => String::new(),
            Form::Byte | Form::Short => (a as i32).to_string(),
            Form::Scope => a.to_string(),
            Form::Line => format!("line={a}"),
            Form::Name => pool.name(a)?,
            Form::String => literal(1)?,
            Form::Int => literal(3)?,
            Form::Uint => literal(4)?,
            Form::Double => literal(6)?,
            Form::Namespace => pool.namespace(a)?.to_string(),
            Form::Local => format!("local_{a}"),
            Form::Locals => format!("local_{a}, local_{b}"),
            Form::Slot => format!("slot#{a}"),
            Form::Args => format!("argc={a}"),
            Form::Method => format!("method#{a}"),
            Form::Class => format!("class#{a}"),
            Form::Catch => format!("exc#{a}"),
            Form::NameArgs => format!("{}, argc={b}", pool.name(a)?),
            Form::MethodArgs => format!("method#{a}, argc={b}"),
            Form::DispatchArgs => format!("disp={a}, argc={b}"),
            Form::Branch => format_branch(self.end, a as i32),
            Form::Table => {
                let mut result =
                    format!("default={} cases=[", format_branch(self.offset, a as i32));
                for (i, &delta) in self.cases.iter().enumerate() {
                    if i > 0 {
                        result.push_str(", ");
                    }
                    let _ = write!(result, "{}", format_branch(self.offset, delta));
                }
                result.push(']');
                result
            }
            Form::Debug => format!(
                "type={} name={:?} reg={}",
                b >> 8,
                pool.identifier(a)?,
                b & 255
            ),
        })
    }
}

fn format_branch(base: usize, delta: i32) -> String {
    match base.checked_add_signed(delta as isize) {
        Some(target) => format!("-> 0x{target:04x} ({delta:+})"),
        None => format!("-> <invalid> ({delta:+})"),
    }
}

/// Stop at the first invalid instruction; the next method has its own reader.
pub fn decode(code: &[u8]) -> impl Iterator<Item = Result<Op, String>> + '_ {
    let mut reader = Reader::new(code);
    let mut failed = false;
    std::iter::from_fn(move || {
        if failed || reader.remaining() == 0 {
            return None;
        }
        let op = Op::read(&mut reader);
        failed = op.is_err();
        Some(op)
    })
}
