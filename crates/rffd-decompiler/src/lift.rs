use crate::{
    Binary as B, BlockId, Budget, Cast, DecompileError, EdgeKind, IrInstruction as I, Literal,
    MethodIr, Operation as O, Property, Region, Result, SsaValue, Type, Unary as U,
    cfg::Layout,
    identifier,
    ssa::{self, Frame, Local, Method},
    type_name,
};
use rffd_core::{
    abc::{Abc, Body, Class, MethodKind, Multiname, TraitKind},
    opcode::{Code as C, Op, decode},
};
use std::collections::{HashMap, HashSet};

fn bad(text: &str) -> DecompileError {
    DecompileError::Invalid(text.into())
}

pub fn lift_avm2(abc: &Abc<'_>, method: usize, budget: &mut Budget) -> Result<MethodIr> {
    let body = abc.body(method).ok_or_else(|| bad("missing method body"))?;
    let owner = abc.classes.iter().find(|class| {
        [&class.instance, &class.statics].iter().any(|scope| {
            scope.initializer == method
                || scope
                    .traits
                    .iter()
                    .any(|t| matches!(t.kind, TraitKind::Method {index, ..} if index == method))
        })
    });
    lift_body(abc, body, owner, budget)
}

pub fn lift_body(
    abc: &Abc<'_>,
    body: &Body<'_>,
    owner: Option<&Class>,
    budget: &mut Budget,
) -> Result<MethodIr> {
    let pool = &abc.pool;
    let sig = abc
        .signatures
        .get(body.method)
        .ok_or_else(|| bad("invalid method index"))?;
    let count = body.local_count as usize;
    if count <= sig.param_types.len() || count > 16_384 {
        return Err(bad("invalid register count"));
    }
    if body.init_scope > body.max_scope {
        return Err(bad("invalid initial scope depth"));
    }
    budget.spend(count)?;
    let mut ops = Vec::new();
    let mut debug_names = HashMap::new();
    for decoded in decode(body.code) {
        if ops.len() >= budget.limits().instructions {
            return Err(DecompileError::Limit("instruction count"));
        }
        let op = decoded?;
        budget.spend(1 + op.cases.len())?;
        if op.code == C::Debug && op.b >> 8 == 1 && op.a != 0 {
            debug_names.entry((op.b as usize & 255) + 1).or_insert(op.a);
        }
        ops.push(op);
    }
    let layout = Layout::avm2(&ops, body.code.len(), &body.exceptions, budget)?;
    let mut locals = Vec::with_capacity(count);
    let mut seen = HashSet::new();
    for i in 0..count {
        let param = i.checked_sub(1).filter(|&j| j < sig.param_types.len());
        let (name, ty, parameter) = if i == 0 {
            (
                "this".to_string(),
                owner
                    .map(|c| type_name(pool, c.name))
                    .transpose()?
                    .unwrap_or(Type::Object),
                true,
            )
        } else if i == sig.param_types.len() + 1 && sig.flags & 5 != 0 {
            (
                if sig.flags & 4 != 0 {
                    "rest".into()
                } else {
                    "arguments".into()
                },
                Type::Array,
                true,
            )
        } else {
            let idx = param
                .and_then(|j| sig.param_names.get(j))
                .filter(|&&v| v != 0)
                .or_else(|| debug_names.get(&i));
            let name = match idx {
                Some(&id) if !pool.identifier(id)?.is_empty() => identifier(pool.identifier(id)?),
                _ if param.is_some() => format!("arg{i}"),
                _ => format!("local{i}"),
            };
            let ty = param
                .map(|j| type_name(pool, sig.param_types[j]))
                .transpose()?
                .unwrap_or_default();
            (name, ty, param.is_some())
        };
        budget.text(name.len() + ty.name().len())?;
        let name = if seen.insert(name.clone()) {
            name
        } else {
            format!("__rffd_local{i}")
        };
        locals.push(Local {
            name,
            ty,
            parameter,
        });
    }
    let mut regions = vec![];
    for (i, exc) in body.exceptions.iter().enumerate() {
        let name = if exc.name == 0 {
            format!("error{i}")
        } else {
            identifier(pool.parts(exc.name)?.1)
        };
        let ty = type_name(pool, exc.ty)?;
        budget.text(name.len() + ty.name().len())?;
        regions.push(Region {
            from: exc.from,
            to: exc.to,
            handler: layout.handler_entries[&exc.target],
            name,
            ty,
            catch_all: exc.ty == 0 && exc.name == 0,
        });
    }
    let method = Method {
        index: body.method,
        name: if sig.name == 0 {
            format!("method_{}", body.method)
        } else {
            identifier(pool.identifier(sig.name)?)
        },
        locals,
        stack_limit: body.max_stack as usize,
        scope_limit: (body.max_scope - body.init_scope) as usize,
        regions,
    };
    let context = Context::new(abc, body, owner, budget)?;
    ssa::build(layout, method, budget, |frame, range, edges| {
        for op in &ops[range] {
            frame.offset = op.offset;
            frame.budget.spend(1)?;
            context.translate(frame, op, edges)?;
        }
        Ok(())
    })
}

struct Context<'a> {
    abc: &'a Abc<'a>,
    body: &'a Body<'a>,
    fields: HashMap<u32, (u32, bool)>,
    slots: HashMap<u32, u32>,
}

impl<'a> Context<'a> {
    fn new(
        abc: &'a Abc<'a>,
        body: &'a Body<'a>,
        owner: Option<&Class>,
        budget: &mut Budget,
    ) -> Result<Self> {
        let mut fields = HashMap::new();
        let mut slots = HashMap::new();
        if let Some(c) = owner {
            budget.spend(c.instance.traits.len() + c.statics.traits.len())?;
            for t in c.instance.traits.iter().chain(&c.statics.traits) {
                match t.kind {
                    TraitKind::Slot { ty, .. } => {
                        fields.insert(t.name, (ty, false));
                        if t.slot != 0 {
                            slots.insert(t.slot, t.name);
                        }
                    }
                    TraitKind::Method { index, kind } if kind != MethodKind::Setter => {
                        if let Some(s) = abc.signatures.get(index) {
                            fields.insert(t.name, (s.return_type, kind != MethodKind::Getter));
                        }
                    }
                    _ => {}
                }
            }
        }
        for t in &body.traits {
            if t.slot != 0 {
                slots.insert(t.slot, t.name);
            }
        }
        Ok(Self {
            abc,
            body,
            fields,
            slots,
        })
    }

    fn property(&self, frame: &mut Frame<'_>, op: &Op) -> Result<(Property, Vec<SsaValue>)> {
        let pool = &self.abc.pool;
        let mn = pool.multiname(op.a)?;
        let dynamic = frame.args(mn.runtime_parts())?;
        let local = pool.parts(op.a)?.1;
        frame.budget.text(local.len())?;
        let p = if op.code == C::GetDescendants {
            Property::Descendant(if mn.is_attribute() {
                format!("@{local}")
            } else {
                local.into()
            })
        } else if mn.is_attribute() {
            Property::Attribute((mn.runtime_parts() == 0).then(|| local.to_owned()))
        } else {
            match mn {
                Multiname::Runtime { name, .. } => {
                    Property::Namespaced(name.map(|_| local.to_owned()))
                }
                Multiname::Set { name: None, .. } => Property::Dynamic,
                Multiname::Generic { .. } => Property::Named(type_name(pool, op.a)?.name().into()),
                _ => Property::Named(local.to_string()),
            }
        };
        Ok((p, dynamic))
    }

    fn slot(&self, slot: u32) -> Result<Property> {
        if let Some(&idx) = self.slots.get(&slot) {
            return Ok(Property::Named(self.abc.pool.parts(idx)?.1.into()));
        }
        Ok(Property::Slot(slot))
    }

    fn result_type(&self, mn: u32, call: bool) -> Result<Type> {
        if let Some(&(ty, method)) = self.fields.get(&mn) {
            if method == call {
                return type_name(&self.abc.pool, ty);
            }
            if method {
                return Ok(Type::Function);
            }
        }
        Ok(Type::Any)
    }

    fn translate(&self, f: &mut Frame<'_>, op: &Op, edges: &[(BlockId, EdgeKind)]) -> Result<()> {
        let pool = &self.abc.pool;
        let (a, code) = (op.a, op.code);
        match code {
            C::Nop
            | C::Label
            | C::Bkpt
            | C::BkptLine
            | C::Timestamp
            | C::Debug
            | C::DebugFile
            | C::DebugLine
            | C::Jump => {}
            C::PushNull => f.literal(Literal::Null)?,
            C::PushUndefined => f.literal(Literal::Undefined)?,
            C::PushTrue | C::PushFalse => f.literal(Literal::Bool(code == C::PushTrue))?,
            C::PushNaN => f.literal(Literal::Number(f64::NAN))?,
            C::PushByte | C::PushShort => f.literal(Literal::Int(a as i32))?,
            C::PushInt => f.literal(Literal::Int(
                *pool.ints.get(a as usize).ok_or_else(|| bad("int index"))?,
            ))?,
            C::PushUint => f.literal(Literal::Uint(
                *pool
                    .uints
                    .get(a as usize)
                    .ok_or_else(|| bad("uint index"))?,
            ))?,
            C::PushDouble => f.literal(Literal::Number(
                *pool
                    .doubles
                    .get(a as usize)
                    .ok_or_else(|| bad("double index"))?,
            ))?,
            C::PushString => f.literal(Literal::String(pool.string(a)?.into()))?,
            C::PushNamespace => {
                let ns = f.def(
                    O::Const(Literal::String(pool.namespace(a)?.into())),
                    vec![],
                    Type::String,
                )?;
                f.value(
                    O::Intrinsic("Namespace".into()),
                    vec![ns],
                    Type::Named("Namespace".into()),
                )?;
            }
            C::Pop => {
                let value = f.pop()?;
                f.effect(O::Discard, vec![value]);
            }
            C::Dup => f.push(f.peek()?)?,
            C::Swap => f.swap()?,
            C::GetLocal | C::GetLocal0 | C::GetLocal1 | C::GetLocal2 | C::GetLocal3 => {
                f.push(f.register(a)?)?
            }
            C::SetLocal | C::SetLocal0 | C::SetLocal1 | C::SetLocal2 | C::SetLocal3 => {
                let v = f.pop()?;
                f.store(a, v)?;
            }
            C::Kill => f.kill(a)?,
            C::PushScope | C::PushWith => {
                f.effect(
                    if code == C::PushWith {
                        O::PushWith
                    } else {
                        O::PushScope
                    },
                    vec![f.peek()?],
                );
                f.push_scope()?;
            }
            C::PopScope => {
                f.pop_scope()?;
                f.effect(O::PopWith, vec![]);
            }
            C::GetScopeObject => f.push(f.scope(a as usize)?)?,
            C::GetOuterScope => f.value(O::OuterScope(a), vec![], Type::Object)?,
            C::GetGlobalScope => f.value(O::Scope, vec![], Type::Object)?,
            C::FindPropStrict | C::FindProperty | C::FindDef => {
                let dynamic = f.args(pool.multiname(a)?.runtime_parts())?;
                let mode = match code {
                    C::FindPropStrict => crate::Lookup::Strict,
                    C::FindDef => crate::Lookup::Definition,
                    _ => crate::Lookup::Property,
                };
                let name = pool.name(a)?;
                f.budget.text(name.len())?;
                f.value(
                    O::Find {
                        mode,
                        multiname: a,
                        name,
                    },
                    dynamic,
                    Type::Object,
                )?;
            }
            C::GetLex => {
                let ty = type_name(pool, a)?;
                f.budget.text(ty.name().len())?;
                f.value(
                    O::Name(ty.name().into()),
                    vec![],
                    self.result_type(a, false)?,
                )?;
            }
            C::GetProperty
            | C::SetProperty
            | C::DeleteProperty
            | C::InitProperty
            | C::GetDescendants
            | C::GetSuper
            | C::SetSuper
            | C::SetPropertyLate
            | C::DeletePropertyLate => {
                let set = matches!(
                    code,
                    C::SetProperty | C::InitProperty | C::SetSuper | C::SetPropertyLate
                );
                let delete = matches!(code, C::DeleteProperty | C::DeletePropertyLate);
                let rhs = set.then(|| f.pop()).transpose()?;
                let (key, dynamic) = if matches!(code, C::SetPropertyLate | C::DeletePropertyLate) {
                    (Property::Dynamic, vec![f.pop()?])
                } else {
                    self.property(f, op)?
                };
                let receiver = f.pop()?;
                let mut args = if matches!(code, C::GetSuper | C::SetSuper) {
                    vec![f.def(O::Name("super".into()), vec![], Type::Object)?]
                } else {
                    vec![receiver]
                };
                args.extend(dynamic);
                if let Some(value) = rhs {
                    args.push(value);
                    f.effect(O::Set(key), args);
                } else if delete {
                    f.value(O::Delete(key), args, Type::Boolean)?;
                } else {
                    let ty = if code == C::GetDescendants {
                        Type::XmlList
                    } else {
                        self.result_type(a, false)?
                    };
                    f.value(O::Get(key), args, ty)?;
                }
            }
            C::GetSlot | C::SetSlot | C::GetGlobalSlot | C::SetGlobalSlot => {
                let rhs = matches!(code, C::SetSlot | C::SetGlobalSlot)
                    .then(|| f.pop())
                    .transpose()?;
                let receiver = if matches!(code, C::GetGlobalSlot | C::SetGlobalSlot) {
                    f.def(O::Scope, vec![], Type::Object)?
                } else {
                    f.pop()?
                };
                let key = self.slot(a)?;
                if let Property::Named(s) = &key {
                    f.budget.text(s.len())?;
                }
                if let Some(value) = rhs {
                    f.effect(O::Set(key), vec![receiver, value]);
                } else {
                    f.value(O::Get(key), vec![receiver], Type::Any)?;
                }
            }
            C::NewObject | C::NewArray => {
                let array = code == C::NewArray;
                let args = f.args(a as usize * if array { 1 } else { 2 })?;
                f.value(
                    if array { O::Array } else { O::Object },
                    args,
                    if array { Type::Array } else { Type::Object },
                )?;
            }
            C::NewFunction => {
                if self.abc.signatures.get(a as usize).is_none() {
                    return Err(bad("function reference"));
                }
                f.value(O::Closure(a as usize), vec![], Type::Function)?;
            }
            C::NewClass => {
                let base = f.pop()?;
                let class = self
                    .abc
                    .classes
                    .get(a as usize)
                    .ok_or_else(|| bad("class index"))?;
                f.value(
                    O::NewClass(a as usize),
                    vec![base],
                    type_name(pool, class.name)?,
                )?;
            }
            C::NewActivation => f.value(O::Activation, vec![], Type::Object)?,
            C::NewCatch => {
                let exc = self
                    .body
                    .exceptions
                    .get(a as usize)
                    .ok_or_else(|| bad("exception index"))?;
                let name = if exc.name == 0 {
                    format!("error{a}")
                } else {
                    identifier(pool.parts(exc.name)?.1)
                };
                f.value(O::CatchScope(name), vec![], Type::Object)?;
            }
            C::Call | C::Construct | C::ConstructSuper | C::ApplyType => {
                let n = a as usize;
                if code == C::ConstructSuper {
                    let args = f.args(n)?;
                    f.pop()?;
                    f.effect(O::ConstructSuper, args);
                } else {
                    let args = f.args(n + if code == C::Call { 2 } else { 1 })?;
                    let kind = match code {
                        C::Call => O::CallWithReceiver,
                        C::ApplyType => O::ApplyType,
                        _ => O::Construct,
                    };
                    f.value(kind, args, Type::Any)?;
                }
            }
            C::CallStatic | C::CallMethod => {
                let args = f.args(op.b as usize + 1)?;
                if code == C::CallStatic {
                    let sig = self
                        .abc
                        .signatures
                        .get(a as usize)
                        .ok_or_else(|| bad("static method index"))?;
                    f.value(
                        O::CallStatic(a as usize),
                        args,
                        type_name(pool, sig.return_type)?,
                    )?;
                } else {
                    f.value(O::CallProperty(Property::Slot(a)), args, Type::Any)?;
                }
            }
            C::CallProperty
            | C::CallPropLex
            | C::CallSuper
            | C::CallSuperVoid
            | C::CallPropVoid
            | C::ConstructProp => {
                let values = f.args(op.b as usize)?;
                let (key, dynamic) = self.property(f, op)?;
                let receiver = f.pop()?;
                let mut args = if matches!(code, C::CallSuper | C::CallSuperVoid) {
                    vec![f.def(O::Name("super".into()), vec![], Type::Object)?]
                } else {
                    vec![receiver]
                };
                args.extend(dynamic);
                args.extend(values);
                match code {
                    C::CallPropVoid | C::CallSuperVoid => f.effect(O::CallProperty(key), args),
                    C::ConstructProp => {
                        f.value(O::ConstructProperty(key), args, type_name(pool, a)?)?
                    }
                    _ => f.value(O::CallProperty(key), args, self.result_type(a, true)?)?,
                }
            }
            C::IfTrue | C::IfFalse => {
                let condition = f.pop()?;
                f.branch(condition, edges);
            }
            C::IfEq
            | C::IfNe
            | C::IfStrictEq
            | C::IfStrictNe
            | C::IfLt
            | C::IfLe
            | C::IfGt
            | C::IfGe
            | C::IfNlt
            | C::IfNle
            | C::IfNgt
            | C::IfNge => {
                let args = f.args(2)?;
                let bin = binary(code)?;
                let mut condition = f.def(O::Binary(bin), args, Type::Boolean)?;
                // `!(a < b)` differs from `a >= b` for NaN.
                if matches!(code, C::IfNlt | C::IfNle | C::IfNgt | C::IfNge) {
                    condition = f.def(O::Unary(U::Not), vec![condition], Type::Boolean)?;
                }
                f.branch(condition, edges);
            }
            C::LookupSwitch => {
                let v = f.pop()?;
                f.instructions.push(I::Switch(v));
            }
            C::ReturnVoid | C::ReturnValue => {
                let value = (code == C::ReturnValue).then(|| f.pop()).transpose()?;
                f.instructions.push(I::Return { value });
            }
            C::Throw => {
                let v = f.pop()?;
                f.instructions.push(I::Throw(v));
            }
            C::IncLocal | C::IncLocalI | C::DecLocal | C::DecLocalI => {
                let (unary, ty) = unary(code)?;
                let value = f.def(O::Unary(unary), vec![f.register(a)?], ty)?;
                f.store(a, value)?;
            }
            C::Negate
            | C::NegateI
            | C::Not
            | C::BitNot
            | C::Increment
            | C::IncrementI
            | C::Decrement
            | C::DecrementI
            | C::TypeOf => {
                let (unary, ty) = unary(code)?;
                let value = f.pop()?;
                f.value(O::Unary(unary), vec![value], ty)?;
            }
            C::CoerceA | C::CheckFilter => {
                f.peek()?;
            }
            C::ConvertB
            | C::ConvertD
            | C::ConvertI
            | C::ConvertO
            | C::ConvertS
            | C::ConvertU
            | C::CoerceB
            | C::CoerceD
            | C::CoerceI
            | C::CoerceO
            | C::CoerceS
            | C::CoerceU
            | C::Coerce
            | C::IsType
            | C::AsType => {
                let ty = match code {
                    C::ConvertB | C::CoerceB => Type::Boolean,
                    C::ConvertD | C::CoerceD => Type::Number,
                    C::ConvertI | C::CoerceI => Type::Int,
                    C::ConvertO | C::CoerceO => Type::Object,
                    C::ConvertS | C::CoerceS => Type::String,
                    C::ConvertU | C::CoerceU => Type::Uint,
                    _ => type_name(pool, a)?,
                };
                let kind = match code {
                    C::CoerceB
                    | C::CoerceD
                    | C::CoerceI
                    | C::CoerceO
                    | C::CoerceS
                    | C::CoerceU
                    | C::Coerce => Cast::Coerce,
                    C::IsType => Cast::Is,
                    C::AsType => Cast::As,
                    _ => Cast::Convert,
                };
                let v = f.pop()?;
                f.budget.text(ty.name().len())?;
                let result = if kind == Cast::Is {
                    Type::Boolean
                } else {
                    ty.clone()
                };
                f.value(O::Cast(kind, ty), vec![v], result)?;
            }
            C::Dxns | C::DxnsLate => {
                let v = if code == C::Dxns {
                    let s = pool.string(a)?;
                    f.budget.text(s.len())?;
                    f.def(O::Const(Literal::String(s.into())), vec![], Type::String)?
                } else {
                    f.pop()?
                };
                f.effect(O::DefaultXmlNamespace, vec![v]);
            }
            C::EscXAttr | C::EscXElem => {
                let v = f.pop()?;
                f.value(O::XmlEscape(code == C::EscXAttr), vec![v], Type::String)?;
            }
            C::HasNext2 => f.has_next(a, op.b)?,
            C::HasNext | C::NextName | C::NextValue => {
                let args = f.args(2)?;
                let op = match code {
                    C::HasNext => O::Intrinsic("__hasNext".into()),
                    C::NextName => O::NextKey,
                    _ => O::NextValue,
                };
                f.value(op, args, Type::Any)?;
            }
            C::Li8 | C::Li16 | C::Li32 | C::Lf32 | C::Lf64 | C::Sxi1 | C::Sxi8 | C::Sxi16 => {
                let arg = f.pop()?;
                f.value(
                    O::Intrinsic(format!("avm2.intrinsics.memory.{}", code.mnemonic())),
                    vec![arg],
                    if matches!(code, C::Lf32 | C::Lf64) {
                        Type::Number
                    } else {
                        Type::Int
                    },
                )?;
            }
            C::Si8 | C::Si16 | C::Si32 | C::Sf32 | C::Sf64 => {
                let args = f.args(2)?;
                f.effect(
                    O::Intrinsic(format!("avm2.intrinsics.memory.{}", code.mnemonic())),
                    args,
                );
            }
            C::Add
            | C::AddI
            | C::Subtract
            | C::SubtractI
            | C::Multiply
            | C::MultiplyI
            | C::Divide
            | C::Modulo
            | C::BitAnd
            | C::BitOr
            | C::BitXor
            | C::LShift
            | C::RShift
            | C::URShift
            | C::Equals
            | C::StrictEquals
            | C::LessThan
            | C::LessEquals
            | C::GreaterThan
            | C::GreaterEquals
            | C::In
            | C::InstanceOf
            | C::IsTypeLate
            | C::AsTypeLate => {
                let args = f.args(2)?;
                f.value(O::Binary(binary(code)?), args, Type::Any)?;
            }
        }
        Ok(())
    }
}

fn binary(code: C) -> Result<B> {
    Ok(match code {
        C::Add => B::Add,
        C::AddI => B::AddInt,
        C::Subtract => B::Sub,
        C::SubtractI => B::SubInt,
        C::Multiply => B::Mul,
        C::MultiplyI => B::MulInt,
        C::Divide => B::Div,
        C::Modulo => B::Mod,
        C::BitAnd => B::BitAnd,
        C::BitOr => B::BitOr,
        C::BitXor => B::BitXor,
        C::LShift => B::Shl,
        C::RShift => B::Shr,
        C::URShift => B::Ushr,
        C::Equals | C::IfEq => B::Eq,
        C::IfNe => B::Ne,
        C::StrictEquals | C::IfStrictEq => B::StrictEq,
        C::IfStrictNe => B::StrictNe,
        C::LessThan | C::IfLt | C::IfNlt => B::Lt,
        C::LessEquals | C::IfLe | C::IfNle => B::Le,
        C::GreaterThan | C::IfGt | C::IfNgt => B::Gt,
        C::GreaterEquals | C::IfGe | C::IfNge => B::Ge,
        C::In => B::In,
        C::InstanceOf => B::InstanceOf,
        C::IsTypeLate => B::Is,
        C::AsTypeLate => B::As,
        _ => return Err(bad("invalid binary operation")),
    })
}

fn unary(code: C) -> Result<(U, Type)> {
    Ok(match code {
        C::Negate => (U::Neg, Type::Number),
        C::NegateI => (U::NegInt, Type::Int),
        C::Not => (U::Not, Type::Boolean),
        C::BitNot => (U::BitNot, Type::Int),
        C::TypeOf => (U::TypeOf, Type::String),
        C::Increment | C::IncLocal => (U::Increment, Type::Number),
        C::Decrement | C::DecLocal => (U::Decrement, Type::Number),
        C::IncrementI | C::IncLocalI => (U::IncrementInt, Type::Int),
        C::DecrementI | C::DecLocalI => (U::DecrementInt, Type::Int),
        _ => return Err(bad("invalid unary operation")),
    })
}
