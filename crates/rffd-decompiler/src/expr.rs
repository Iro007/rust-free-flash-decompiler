use crate::{
    Binary as B, Cast, DecompileError, Literal, Operation as O, Property, Result, Type, Unary as U,
    identifier, names::quoted,
};
use rffd_core::Vm;
use std::collections::HashMap;

const ATOMIC: u8 = 17;
const MEMBER: u8 = 16;
const PREFIX: u8 = 15;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Kind {
    #[default]
    Value,
    String,
    Numeric,
    Scope,
    Activation,
    Catch,
    Class,
}

#[derive(Clone, Default)]
pub(crate) struct Atom {
    pub text: String,
    pub kind: Kind,
    precedence: u8,
    pub inverse: Option<String>,
}

impl Atom {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            precedence: ATOMIC,
            ..Self::default()
        }
    }

    fn expr(text: String, precedence: u8) -> Self {
        Self {
            text,
            precedence,
            ..Self::default()
        }
    }

    fn special(text: impl Into<String>, kind: Kind) -> Self {
        Self {
            text: text.into(),
            kind,
            precedence: ATOMIC,
            inverse: None,
        }
    }

    fn literal(lit: &Literal) -> Self {
        match lit {
            Literal::String(_) => Self::special(lit.source(), Kind::String),
            Literal::Int(_) | Literal::Uint(_) | Literal::Number(_) => {
                let mut atom = Self::special(lit.source(), Kind::Numeric);
                if atom.text.starts_with('-') {
                    atom.precedence = PREFIX;
                }
                atom
            }
            _ => Self::new(lit.source()),
        }
    }

    pub fn in_context(&self, minimum: u8) -> String {
        if self.precedence < minimum {
            format!("({})", self.text)
        } else {
            self.text.clone()
        }
    }

    fn receiver(&self) -> String {
        if self.kind == Kind::Numeric {
            format!("({})", self.text)
        } else {
            self.in_context(MEMBER)
        }
    }

    pub fn negate(&self) -> String {
        self.inverse
            .clone()
            .unwrap_or_else(|| format!("!{}", self.in_context(PREFIX)))
    }

    pub fn conditional(&self, yes: &Self, no: &Self) -> Self {
        let reusable = self.precedence == ATOMIC
            && self
                .text
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$'));
        if reusable && no.text == self.text
            || no.text == "false" && self.is_boolean_expression() && yes.is_boolean_expression()
        {
            return binary(B::And, self, yes);
        }
        if reusable && yes.text == self.text
            || yes.text == "true" && self.is_boolean_expression() && no.is_boolean_expression()
        {
            return binary(B::Or, self, no);
        }
        Self::expr(
            format!("{} ? {} : {}", self.in_context(3), yes.text, no.text),
            2,
        )
    }

    fn is_boolean_expression(&self) -> bool {
        matches!(self.precedence, 9 | 10) || matches!(self.text.as_str(), "true" | "false")
    }

    pub fn string_value(&self) -> Option<String> {
        (self.kind == Kind::String)
            .then(|| serde_json::from_str(&self.text).ok())
            .flatten()
    }
}

pub(crate) fn binary(op: B, left: &Atom, right: &Atom) -> Atom {
    let (symbol, precedence) = match op {
        B::Mul | B::MulInt => ("*", 14),
        B::Div => ("/", 14),
        B::Mod => ("%", 14),
        B::Add | B::AddInt => ("+", 13),
        B::Sub | B::SubInt => ("-", 13),
        B::Shl => ("<<", 12),
        B::Shr => (">>", 12),
        B::Ushr => (">>>", 12),
        B::Lt => ("<", 10),
        B::Le => ("<=", 10),
        B::Gt => (">", 10),
        B::Ge => (">=", 10),
        B::In => ("in", 10),
        B::InstanceOf => ("instanceof", 10),
        B::Is => ("is", 10),
        B::As => ("as", 10),
        B::Eq => ("==", 9),
        B::Ne => ("!=", 9),
        B::StrictEq => ("===", 9),
        B::StrictNe => ("!==", 9),
        B::BitAnd => ("&", 8),
        B::BitXor => ("^", 7),
        B::BitOr => ("|", 6),
        B::And => ("&&", 5),
        B::Or => ("||", 4),
    };
    let lhs = left.in_context(precedence);
    let rhs = right.in_context(precedence + 1);
    let text = format!("{lhs} {symbol} {rhs}");
    if matches!(op, B::AddInt | B::SubInt | B::MulInt) {
        return Atom::expr(format!("int({text})"), MEMBER);
    }
    let mut atom = Atom::expr(text, precedence);
    atom.inverse = match op {
        B::Eq => Some("!="),
        B::Ne => Some("=="),
        B::StrictEq => Some("!=="),
        B::StrictNe => Some("==="),
        _ => None,
    }
    .map(|symbol| format!("{lhs} {symbol} {rhs}"));
    atom
}

fn unary(vm: Vm, op: U, arg: &Atom, input: &Type) -> Atom {
    match op {
        U::Not => {
            let mut result =
                Atom::expr(arg.negate(), if arg.inverse.is_some() { 2 } else { PREFIX });
            result.inverse = Some(arg.text.clone());
            result
        }
        U::Neg => Atom::expr(format!("-{}", arg.in_context(PREFIX + 1)), PREFIX),
        U::NegInt => Atom::expr(format!("int(-{})", arg.in_context(PREFIX + 1)), MEMBER),
        U::BitNot => Atom::expr(format!("~{}", arg.in_context(PREFIX)), PREFIX),
        U::TypeOf | U::Avm1TypeOf => {
            Atom::expr(format!("typeof {}", arg.in_context(PREFIX)), PREFIX)
        }
        U::Increment | U::IncrementInt | U::Decrement | U::DecrementInt => {
            let token = if matches!(op, U::Increment | U::IncrementInt) {
                "+"
            } else {
                "-"
            };
            let integer = matches!(op, U::DecrementInt | U::IncrementInt);
            let operand = match input {
                Type::Int | Type::Uint => arg.in_context(13),
                _ if integer => format!("int({})", arg.text),
                Type::Number => arg.in_context(13),
                _ if vm == Vm::Avm1 => format!("Number({})", arg.text),
                _ => format!("+{}", arg.in_context(PREFIX + 1)),
            };
            let text = format!("{operand} {token} 1");
            if integer {
                Atom::expr(format!("int({text})"), MEMBER)
            } else {
                Atom::expr(text, 13)
            }
        }
    }
}

fn variable(name: &Atom, vm: Vm) -> String {
    if let Some(s) = name.string_value() {
        if s.is_empty() {
            return "this".into();
        }
        if vm == Vm::Avm1
            && matches!(
                s.as_str(),
                "this" | "super" | "_global" | "_root" | "_parent" | "arguments"
            )
        {
            return s;
        }
        if s.split('.')
            .all(|part| !part.is_empty() && identifier(part) == part)
        {
            return s;
        }
        return identifier(&s);
    }
    if vm == Vm::Avm1 {
        format!("eval({})", name.text)
    } else {
        format!("this[{}]", name.text)
    }
}

fn arguments(args: &[Atom]) -> String {
    args.iter()
        .map(|arg| arg.text.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn invalid() -> DecompileError {
    DecompileError::Invalid("invalid expression arity".into())
}

fn xml_name(s: &str) -> String {
    if s == "*" {
        return s.into();
    }
    if let Some(attr) = s.strip_prefix('@')
        && !attr.starts_with('@')
    {
        return format!("@{}", xml_name(attr));
    }
    if identifier(s) == s {
        s.into()
    } else {
        format!("[{}]", quoted(s))
    }
}

fn property(key: &Property, args: &[Atom]) -> Result<(String, usize)> {
    let obj = args.first().ok_or_else(invalid)?;
    let receiver = obj.receiver();
    let arg = |i: usize| args.get(i).ok_or_else(invalid);
    let named = |name: &str| {
        let name = identifier(name);
        if matches!(obj.kind, Kind::Scope | Kind::Activation) {
            name
        } else if obj.kind == Kind::Catch {
            receiver.clone()
        } else {
            format!("{receiver}.{name}")
        }
    };
    Ok(match key {
        Property::Named(name) => (named(name), 1),
        Property::Slot(n) if obj.kind == Kind::Catch && *n == 1 => (receiver, 1),
        Property::Slot(n) => (named(&format!("slot{n}")), 1),
        Property::Dynamic => {
            let value = arg(1)?;
            let member = match value.string_value() {
                Some(name) if !name.is_empty() && identifier(&name) == name => named(&name),
                _ => format!("{receiver}[{}]", value.text),
            };
            (member, 2)
        }
        Property::Attribute(Some(s)) => (format!("{receiver}.@{}", xml_name(s)), 1),
        Property::Attribute(None) => (format!("{receiver}.@[{}]", arg(1)?.text), 2),
        Property::Descendant(s) => (format!("{receiver}..{}", xml_name(s)), 1),
        Property::Namespaced(Some(name)) => (
            format!("{receiver}.{}::{}", arg(1)?.text, identifier(name)),
            2,
        ),
        Property::Namespaced(None) => (
            format!("{receiver}.{}::[{}]", arg(1)?.text, arg(2)?.text),
            3,
        ),
    })
}

const TIMELINE_PROPERTIES: [&str; 22] = [
    "_x",
    "_y",
    "_xscale",
    "_yscale",
    "_currentframe",
    "_totalframes",
    "_alpha",
    "_visible",
    "_width",
    "_height",
    "_rotation",
    "_target",
    "_framesloaded",
    "_name",
    "_droptarget",
    "_url",
    "_highquality",
    "_focusrect",
    "_soundbuftime",
    "_quality",
    "_xmouse",
    "_ymouse",
];

#[derive(Default)]
pub(crate) struct Bindings {
    pub nested: HashMap<usize, String>,
    pub methods: HashMap<usize, String>,
    pub classes: HashMap<usize, String>,
}

impl Bindings {
    pub fn nested(&self, id: usize) -> Result<&str> {
        self.nested
            .get(&id)
            .map(String::as_str)
            .ok_or_else(|| DecompileError::Unsupported(format!("unresolved child method #{id}")))
    }

    pub fn render(
        &self,
        vm: Vm,
        op: &O,
        args: &[Atom],
        input: &Type,
        warnings: &mut Vec<String>,
    ) -> Result<Atom> {
        let get = |i: usize| args.get(i).ok_or_else(invalid);
        let rest = |i: usize| args.get(i..).ok_or_else(invalid);
        let call = |name: &str, params: &[Atom]| {
            Atom::expr(format!("{name}({})", arguments(params)), MEMBER)
        };
        let warn = |warnings: &mut Vec<String>, msg: &str| {
            if warnings.len() < 64 && !warnings.iter().any(|s| s == msg) {
                warnings.push(msg.into());
            }
        };
        Ok(match op {
            O::Const(lit) => Atom::literal(lit),
            O::Copy | O::Store(_) | O::Discard => get(0)?.clone(),
            O::Kill(_) => Atom::new("undefined"),
            O::Name(name) => Atom::new(name),
            O::Unary(op) => unary(vm, *op, get(0)?, input),
            O::Binary(op) => binary(*op, get(0)?, get(1)?),
            O::Cast(kind, ty) => {
                let arg = get(0)?;
                if !matches!(kind, Cast::Is) && (input == ty || ty == &Type::Any) {
                    arg.clone()
                } else {
                    let target = Atom::new(ty.name());
                    match kind {
                        Cast::Avm1Condition => arg.clone(),
                        Cast::As => binary(B::As, arg, &target),
                        Cast::Is => binary(B::Is, arg, &target),
                        Cast::Coerce if arg.text == "null" && !ty.numeric() => arg.clone(),
                        Cast::Coerce
                            if matches!(ty, Type::String | Type::Object | Type::Named(_)) =>
                        {
                            arg.clone()
                        }
                        _ => call(ty.name(), args),
                    }
                }
            }
            O::Get(key)
            | O::Set(key)
            | O::Delete(key)
            | O::CallProperty(key)
            | O::ConstructProperty(key) => {
                let (mut member, n) = property(key, args)?;
                if matches!(key, Property::Slot(_)) && get(0)?.kind != Kind::Catch {
                    warn(warnings, "Unresolved numeric slot or dispatch ID");
                }
                if vm == Vm::Avm1
                    && matches!(key, Property::Dynamic)
                    && matches!(op, O::CallProperty(_) | O::ConstructProperty(_))
                    && matches!(get(1)?.text.as_str(), "\"\"" | "undefined")
                {
                    member = get(0)?.receiver();
                }
                match op {
                    O::Set(_) => {
                        let value = get(n)?;
                        if value.kind == Kind::Class
                            || (matches!(get(0)?.kind, Kind::Activation | Kind::Catch)
                                && member == value.text)
                        {
                            Atom::default()
                        } else {
                            Atom::expr(format!("{member} = {}", value.text), 1)
                        }
                    }
                    O::Delete(_) => Atom::expr(format!("delete {member}"), PREFIX),
                    O::CallProperty(_) => call(&member, rest(n)?),
                    O::ConstructProperty(_) => call(&format!("new {member}"), rest(n)?),
                    _ => Atom::expr(member, MEMBER),
                }
            }
            O::Variable => Atom::new(variable(get(0)?, vm)),
            O::SetVariable | O::DefineVariable => {
                let name = get(0)?;
                let rhs = args
                    .get(1)
                    .map_or(String::new(), |v| format!(" = {}", v.text));
                if name.kind != Kind::String {
                    Atom::expr(format!("this[{}]{rhs}", name.text), 1)
                } else {
                    let decl = if matches!(op, O::DefineVariable) {
                        "var "
                    } else {
                        ""
                    };
                    Atom::expr(format!("{decl}{}{rhs}", variable(name, vm)), 1)
                }
            }
            O::DeleteVariable => Atom::expr(format!("delete {}", variable(get(0)?, vm)), PREFIX),
            O::TimelineProperty | O::SetTimelineProperty => {
                let object = get(0)?;
                let field = get(1)?;
                if let Some(prop) = field
                    .text
                    .parse::<usize>()
                    .ok()
                    .and_then(|idx| TIMELINE_PROPERTIES.get(idx))
                {
                    let member = format!("{}.{prop}", variable(object, vm));
                    if matches!(op, O::SetTimelineProperty) {
                        Atom::expr(format!("{member} = {}", get(2)?.text), 1)
                    } else {
                        Atom::expr(member, MEMBER)
                    }
                } else {
                    call(
                        if matches!(op, O::TimelineProperty) {
                            "getProperty"
                        } else {
                            "setProperty"
                        },
                        args,
                    )
                }
            }
            O::Call => call(&get(0)?.receiver(), rest(1)?),
            O::CallWithReceiver => {
                let callee = get(0)?.receiver();
                if matches!(get(1)?.text.as_str(), "null" | "undefined")
                    || get(1)?.kind == Kind::Scope
                {
                    call(&callee, rest(2)?)
                } else {
                    call(&format!("{callee}.call"), rest(1)?)
                }
            }
            O::CallStatic(i) => {
                if let Some(name) = self.methods.get(i) {
                    call(name, rest(1)?)
                } else {
                    warn(warnings, "Unresolved static method reference");
                    call(&format!("method_{i}"), rest(1)?)
                }
            }
            O::Construct => call(&format!("new {}", get(0)?.receiver()), rest(1)?),
            O::ConstructSuper => call("super", args),
            O::ApplyType => Atom::expr(
                format!("{}.<{}>", get(0)?.receiver(), arguments(rest(1)?)),
                MEMBER,
            ),
            O::Array => Atom::new(format!("[{}]", arguments(args))),
            O::Object => {
                let mut items = Vec::new();
                if !args.len().is_multiple_of(2) {
                    return Err(invalid());
                }
                for [key, value] in args.as_chunks::<2>().0 {
                    let name = key
                        .string_value()
                        .filter(|s| identifier(s) == *s)
                        .unwrap_or_else(|| key.text.clone());
                    items.push(format!("{name}: {}", value.text));
                }
                Atom::new(format!("{{{}}}", items.join(", ")))
            }
            O::Intrinsic(name) => {
                if name.starts_with("__") {
                    warn(warnings, "Runtime-specific intrinsic retained");
                }
                call(name, args)
            }
            O::Closure(i) => Atom::expr(self.nested(*i)?.into(), 2),
            O::Caught(name) => Atom::new(name),
            O::CatchScope(name) => Atom::special(name, Kind::Catch),
            O::NewClass(i) => Atom::special(
                self.classes
                    .get(i)
                    .cloned()
                    .unwrap_or_else(|| format!("Class{i}")),
                Kind::Class,
            ),
            O::Activation => Atom::special("this", Kind::Activation),
            O::Find { .. } => {
                if !args.is_empty() {
                    warn(warnings, "Runtime lexical scope lookup approximated");
                }
                Atom::special("this", Kind::Scope)
            }
            O::Scope => Atom::special(if vm == Vm::Avm1 { "_global" } else { "this" }, Kind::Scope),
            O::OuterScope(_) => Atom::special("this", Kind::Scope),
            O::XmlEscape(attribute) => {
                let value = &get(0)?.text;
                let code = if *attribute {
                    format!("(<a v={{{value}}}/>).toXMLString().split('\"')[1]")
                } else {
                    format!("(<a>{{{value}}}</a>).children().toXMLString()")
                };
                Atom::expr(code, MEMBER)
            }
            O::DefaultXmlNamespace => {
                Atom::expr(format!("default xml namespace = {}", get(0)?.text), 1)
            }
            O::GotoFrame(play, scene) => {
                let name = if *play { "gotoAndPlay" } else { "gotoAndStop" };
                if *scene == 0 {
                    call(name, args)
                } else {
                    Atom::expr(
                        format!("{name}({} + {scene})", get(0)?.in_context(13)),
                        MEMBER,
                    )
                }
            }
            O::HasNext(_, _) => call("__hasNext", args),
            O::EnumerationObject(_) | O::EnumerationIndex(_) => return Err(invalid()),
            O::NextKey => call("__nextName", args),
            O::NextValue => call("__nextValue", args),
            O::Function { .. }
            | O::With(_)
            | O::Try { .. }
            | O::PushScope
            | O::PushWith
            | O::PopWith => {
                return Err(DecompileError::Invalid("statement in expression".into()));
            }
        })
    }
}
