use crate::{DecompileError, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct BlockId(pub usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EdgeKind {
    Fallthrough,
    UnconditionalJump,
    TrueBranch,
    FalseBranch,
    SwitchCase(i32),
    SwitchDefault,
    ExceptionHandler,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SsaValue(pub u32);

impl SsaValue {
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Location {
    Register(u32),
    Stack(usize),
    Scope(usize),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Type {
    #[default]
    Any,
    Void,
    Boolean,
    Int,
    Uint,
    Number,
    String,
    Object,
    Array,
    Function,
    Xml,
    XmlList,
    Named(String),
}

impl Type {
    pub fn parse(s: &str) -> Self {
        match s {
            "" | "*" => Self::Any,
            "void" => Self::Void,
            "Boolean" => Self::Boolean,
            "int" => Self::Int,
            "uint" => Self::Uint,
            "Number" => Self::Number,
            "String" => Self::String,
            "Object" => Self::Object,
            "Array" => Self::Array,
            "Function" => Self::Function,
            "XML" => Self::Xml,
            "XMLList" => Self::XmlList,
            _ => Self::Named(s.into()),
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Any => "*",
            Self::Void => "void",
            Self::Boolean => "Boolean",
            Self::Int => "int",
            Self::Uint => "uint",
            Self::Number => "Number",
            Self::String => "String",
            Self::Object => "Object",
            Self::Array => "Array",
            Self::Function => "Function",
            Self::Xml => "XML",
            Self::XmlList => "XMLList",
            Self::Named(s) => s,
        }
    }

    pub fn numeric(&self) -> bool {
        matches!(self, Self::Number | Self::Int | Self::Uint)
    }

    pub fn join(&self, other: &Self) -> Self {
        if self == other {
            self.clone()
        } else if self.numeric() && other.numeric() {
            Self::Number
        } else {
            Self::Any
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Literal {
    Undefined,
    Null,
    Bool(bool),
    Int(i32),
    Uint(u32),
    Number(f64),
    String(String),
}

impl Literal {
    pub fn source(&self) -> String {
        match self {
            Self::Undefined => "undefined".into(),
            Self::Null => "null".into(),
            Self::Bool(n) => n.to_string(),
            Self::Int(n) => n.to_string(),
            Self::Uint(n) => n.to_string(),
            Self::Number(n) if n.is_infinite() => {
                if n.is_sign_negative() {
                    "-Infinity".into()
                } else {
                    "Infinity".into()
                }
            }
            Self::Number(n) => n.to_string(),
            Self::String(s) => crate::names::quoted(s),
        }
    }

    pub fn ty(&self) -> Type {
        match self {
            Self::Bool(_) => Type::Boolean,
            Self::Int(_) => Type::Int,
            Self::Uint(_) => Type::Uint,
            Self::Number(_) => Type::Number,
            Self::String(_) => Type::String,
            Self::Null | Self::Undefined => Type::Any,
        }
    }

    pub fn truthy(&self) -> bool {
        match self {
            Self::Undefined | Self::Null => false,
            Self::Bool(v) => *v,
            Self::Int(v) => *v != 0,
            Self::Uint(v) => *v != 0,
            Self::Number(v) => *v != 0. && !v.is_nan(),
            Self::String(v) => !v.is_empty(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Unary {
    Neg,
    NegInt,
    Not,
    BitNot,
    TypeOf,
    Avm1TypeOf,
    Increment,
    Decrement,
    IncrementInt,
    DecrementInt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Binary {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    AddInt,
    SubInt,
    MulInt,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Ushr,
    And,
    Or,
    Eq,
    Ne,
    StrictEq,
    StrictNe,
    Lt,
    Le,
    Gt,
    Ge,
    InstanceOf,
    In,
    Is,
    As,
}

impl Binary {
    pub fn ty(self, lhs: &Type, rhs: &Type) -> Type {
        use Binary::*;
        match self {
            Add if lhs == &Type::String || rhs == &Type::String => Type::String,
            Add if !lhs.numeric() || !rhs.numeric() => Type::Any,
            Add | Sub | Mul | Div | Mod => Type::Number,
            AddInt | SubInt | MulInt | BitAnd | BitOr | BitXor | Shl | Shr => Type::Int,
            Ushr => Type::Uint,
            Or | And => lhs.join(rhs),
            As => Type::Any,
            _ => Type::Boolean,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Cast {
    /// SWF 4–6 use numeric conversion for strings in boolean contexts.
    Avm1Condition,
    Convert,
    Coerce,
    As,
    Is,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Property {
    Named(String),
    Dynamic,
    Namespaced(Option<String>),
    Attribute(Option<String>),
    Descendant(String),
    Slot(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Lookup {
    Property,
    Strict,
    Definition,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Operation {
    Const(Literal),
    Copy,
    /// A write defines a new SSA version of the original register.
    Store(u32),
    Kill(u32),
    Name(String),
    Unary(Unary),
    Binary(Binary),
    Cast(Cast, Type),
    Get(Property),
    Set(Property),
    Delete(Property),
    Variable,
    SetVariable,
    DefineVariable,
    DeleteVariable,
    TimelineProperty,
    SetTimelineProperty,
    GotoFrame(bool, u16),
    Call,
    CallWithReceiver,
    CallProperty(Property),
    ConstructProperty(Property),
    CallStatic(usize),
    Construct,
    ConstructSuper,
    ApplyType,
    Array,
    Object,
    Intrinsic(String),
    Closure(usize),
    Function {
        block: usize,
        name: String,
    },
    With(usize),
    Try {
        body: usize,
        catch: Option<(String, usize)>,
        finally: Option<usize>,
    },
    Caught(String),
    CatchScope(String),
    NewClass(usize),
    Activation,
    Scope,
    Find {
        mode: Lookup,
        multiname: u32,
        name: String,
    },
    OuterScope(u32),
    PushScope,
    PushWith,
    PopWith,
    XmlEscape(bool),
    DefaultXmlNamespace,
    HasNext(u32, u32),
    /// Post-test register projections of the same hasnext2 operation.
    EnumerationObject(u32),
    EnumerationIndex(u32),
    NextKey,
    NextValue,
    Discard,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Expr {
    pub op: Operation,
    pub args: Vec<SsaValue>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Region {
    pub from: usize,
    pub to: usize,
    pub handler: BlockId,
    pub name: String,
    pub ty: Type,
    pub catch_all: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum IrInstruction {
    RawOp {
        offset: usize,
        opcode: u8,
        mnemonic: String,
        operands: String,
    },
    Local {
        dest: SsaValue,
        register: u32,
        name: String,
        ty: Type,
        parameter: bool,
    },
    Phi {
        dest: SsaValue,
        location: Location,
        ty: Type,
        incoming: Vec<(BlockId, SsaValue)>,
    },
    Def {
        offset: usize,
        dest: SsaValue,
        ty: Type,
        expr: Expr,
    },
    Effect {
        offset: usize,
        expr: Expr,
    },
    Region(Region),
    Branch(SsaValue),
    Switch(SsaValue),
    Return {
        value: Option<SsaValue>,
    },
    Throw(SsaValue),
    Warning(String),
}

impl IrInstruction {
    pub fn dest(&self) -> Option<SsaValue> {
        match self {
            Self::Local { dest, .. } | Self::Def { dest, .. } | Self::Phi { dest, .. } => {
                Some(*dest)
            }
            _ => None,
        }
    }

    pub fn ty(&self) -> Option<&Type> {
        match self {
            Self::Local { ty, .. } | Self::Def { ty, .. } | Self::Phi { ty, .. } => Some(ty),
            _ => None,
        }
    }

    pub fn uses(&self, mut f: impl FnMut(SsaValue)) {
        match self {
            Self::Phi { incoming, .. } => incoming.iter().for_each(|(_, v)| f(*v)),
            Self::Def { expr, .. } | Self::Effect { expr, .. } => {
                expr.args.iter().copied().for_each(f)
            }
            Self::Branch(v)
            | Self::Switch(v)
            | Self::Throw(v)
            | Self::Return { value: Some(v) } => f(*v),
            _ => {}
        }
    }

    pub fn map_uses(&mut self, mut f: impl FnMut(SsaValue) -> SsaValue) {
        match self {
            Self::Phi { incoming, .. } => incoming.iter_mut().for_each(|(_, v)| *v = f(*v)),
            Self::Def { expr, .. } | Self::Effect { expr, .. } => {
                expr.args.iter_mut().for_each(|v| *v = f(*v))
            }
            Self::Branch(v)
            | Self::Switch(v)
            | Self::Throw(v)
            | Self::Return { value: Some(v) } => *v = f(*v),
            _ => {}
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BasicBlock {
    pub id: BlockId,
    pub start_offset: usize,
    pub instructions: Vec<IrInstruction>,
    pub successors: Vec<(BlockId, EdgeKind)>,
}

impl BasicBlock {
    pub fn normal_edges(&self) -> impl Iterator<Item = (BlockId, EdgeKind)> + '_ {
        self.successors
            .iter()
            .copied()
            .filter(|(_, kind)| *kind != EdgeKind::ExceptionHandler)
    }

    pub fn successor(&self, kind: EdgeKind) -> Option<BlockId> {
        self.successors
            .iter()
            .find(|(_, k)| *k == kind)
            .map(|(b, _)| *b)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlFlowGraph {
    pub entry: BlockId,
    pub blocks: Vec<BasicBlock>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MethodIr {
    pub method_index: usize,
    pub name: String,
    pub cfg: ControlFlowGraph,
    pub is_ssa: bool,
}

impl MethodIr {
    pub fn instructions(&self) -> impl Iterator<Item = &IrInstruction> {
        self.cfg.blocks.iter().flat_map(|block| &block.instructions)
    }

    pub fn value_count(&self) -> usize {
        self.instructions()
            .filter_map(IrInstruction::dest)
            .map(|v| v.index().saturating_add(1))
            .max()
            .unwrap_or_default()
    }

    pub fn validate(&self) -> Result<()> {
        let predecessors = self.cfg.predecessors()?;
        let mut definitions = std::collections::HashSet::new();
        for ins in self.instructions() {
            if let Some(dest) = ins.dest()
                && !definitions.insert(dest)
            {
                return Err(DecompileError::Invalid("duplicate SSA definition".into()));
            }
            if self.is_ssa && matches!(ins, IrInstruction::RawOp { .. }) {
                return Err(DecompileError::Invalid("unlifted SSA instruction".into()));
            }
        }
        for block in &self.cfg.blocks {
            for ins in &block.instructions {
                let mut valid = true;
                ins.uses(|v| valid &= definitions.contains(&v));
                if !valid {
                    return Err(DecompileError::Invalid("undefined SSA value".into()));
                }
                if let IrInstruction::Phi { incoming, .. } = ins {
                    for (from, _) in incoming {
                        if predecessors[block.id.0].binary_search(from).is_err() {
                            return Err(DecompileError::Invalid("invalid phi predecessor".into()));
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
