//! Structural AVM2 checks for edits. This is not a substitute for runtime type checking.
use crate::{
    abc::{Abc, Body, Constant, Multiname, TraitKind},
    opcode::{Code, Form, Op, decode},
};

type Result<T> = std::result::Result<T, String>;

pub(crate) fn abc(bytes: &[u8], changed: Option<usize>) -> Result<()> {
    let abc = Abc::parse(bytes)?;
    if !(46..=50).contains(&abc.major) {
        return Err("unsupported ABC version".into());
    }
    if changed.is_none() && !valid_tables(&abc) {
        return Err("invalid index in ABC tables".into());
    }
    let mut remaining = 1_000_000;
    for body in &abc.bodies {
        if changed.is_some_and(|i| i != body.method) {
            continue;
        }
        verify_body(&abc, body, &mut remaining)
            .map_err(|e| format!("method #{}: {e}", body.method))?;
    }
    Ok(())
}

fn valid_tables(abc: &Abc<'_>) -> bool {
    let pool = &abc.pool;
    let string = |i: u32| (i as usize) < pool.strings.len();
    let name = |i: u32| (i as usize) < pool.names.len();
    let ns = |i: u32| (i as usize) < pool.namespaces.len();
    let method = |i: usize| i < abc.signatures.len();
    let constant = |c: &Constant| match c.kind {
        0 | 10..=12 => true,
        1 => string(c.index),
        3 => (c.index as usize) < pool.ints.len(),
        4 => (c.index as usize) < pool.uints.len(),
        6 => (c.index as usize) < pool.doubles.len(),
        5 | 8 | 0x16..=0x1a => ns(c.index),
        _ => false,
    };
    let scopes = || {
        abc.scripts
            .iter()
            .chain(abc.classes.iter().flat_map(|c| [&c.instance, &c.statics]))
    };
    let mut traits = scopes()
        .flat_map(|s| &s.traits)
        .chain(abc.bodies.iter().flat_map(|b| &b.traits));
    pool.namespaces.iter().all(|n| string(n.name))
        && pool.namespace_sets.iter().flatten().copied().all(ns)
        && pool.names.iter().all(|mn| match mn {
            Multiname::Any => true,
            Multiname::Generic { base, params } => name(*base) && params.iter().copied().all(name),
            Multiname::Qualified { ns: n, name: s, .. } => ns(*n) && string(*s),
            Multiname::Runtime { name: s, .. } => s.is_none_or(string),
            Multiname::Set { set, name: s, .. } => {
                (*set as usize) < pool.namespace_sets.len() && s.is_none_or(string)
            }
        })
        && abc.signatures.iter().all(|s| {
            string(s.name)
                && name(s.return_type)
                && s.param_types.iter().copied().all(name)
                && s.param_names.iter().copied().all(string)
                && s.optional.iter().all(constant)
        })
        && abc
            .metadata
            .iter()
            .all(|m| string(m.name) && m.items.iter().all(|&(k, v)| string(k) && string(v)))
        && abc.classes.iter().all(|c| {
            name(c.name)
                && name(c.base)
                && c.protected_ns.is_none_or(ns)
                && c.interfaces.iter().copied().all(name)
        })
        && scopes().all(|s| method(s.initializer))
        && traits.all(|t| {
            name(t.name)
                && t.metadata
                    .iter()
                    .all(|&i| (i as usize) < abc.metadata.len())
                && match t.kind {
                    TraitKind::Method { index, .. } => method(index),
                    TraitKind::Class(i) => i < abc.classes.len(),
                    TraitKind::Slot { ty, value, .. } => {
                        name(ty) && value.as_ref().is_none_or(constant)
                    }
                }
        })
}

fn valid_operands(abc: &Abc<'_>, body: &Body<'_>, op: &Op) -> bool {
    let i = op.a as usize;
    let p = &abc.pool;
    match op.code.form() {
        Form::String | Form::Debug => i < p.strings.len(),
        Form::Int => i < p.ints.len(),
        Form::Uint => i < p.uints.len(),
        Form::Double => i < p.doubles.len(),
        Form::Namespace => i < p.namespaces.len(),
        Form::Name | Form::NameArgs => {
            i != 0
                && p.names.get(i).is_some_and(|name| match op.code {
                    Code::GetLex | Code::FindDef => name.runtime_parts() == 0,
                    Code::Coerce | Code::AsType | Code::IsType => {
                        name.runtime_parts() == 0 && !name.is_attribute()
                    }
                    _ => true,
                })
        }
        Form::Slot => i != 0,
        Form::Method | Form::MethodArgs => i < abc.signatures.len(),
        Form::Class => i < abc.classes.len(),
        Form::Catch => i < body.exceptions.len(),
        Form::None if matches!(op.code as u8, 0xd0..=0xd7) => op.a < body.local_count,
        Form::Local => op.a < body.local_count,
        Form::Locals => op.a < body.local_count && op.b < body.local_count,
        Form::Scope if op.code == Code::GetOuterScope => op.a < body.init_scope,
        _ => true,
    }
}

fn effect(abc: &Abc<'_>, op: &Op) -> (u32, u32) {
    use Code::*;
    let n = || abc.pool.names[op.a as usize].runtime_parts() as u32;
    match op.code {
        Bkpt | Nop | Dxns | Kill | Label | Jump | ReturnVoid | PopScope | IncLocal | DecLocal
        | IncLocalI | DecLocalI | Debug | DebugLine | DebugFile | BkptLine | Timestamp => (0, 0),
        PushNull | PushUndefined | PushByte | PushShort | PushTrue | PushFalse | PushNaN
        | PushString | PushInt | PushUint | PushDouble | PushNamespace | HasNext2 | NewFunction
        | NewActivation | NewCatch | GetLocal | GetLocal0 | GetLocal1 | GetLocal2 | GetLocal3
        | GetGlobalScope | GetScopeObject | GetOuterScope | GetGlobalSlot | GetLex | FindDef => {
            (0, 1)
        }
        Throw | DxnsLate | IfTrue | IfFalse | LookupSwitch | PushWith | Pop | PushScope
        | ReturnValue | SetLocal | SetLocal0 | SetLocal1 | SetLocal2 | SetLocal3
        | SetGlobalSlot => (1, 0),
        IfNlt | IfNle | IfNgt | IfNge | IfEq | IfNe | IfLt | IfLe | IfGt | IfGe | IfStrictEq
        | IfStrictNe | Si8 | Si16 | Si32 | Sf32 | Sf64 | SetSlot => (2, 0),
        NextName | NextValue | HasNext | DeletePropertyLate | AsTypeLate | Add | Subtract
        | Multiply | Divide | Modulo | LShift | RShift | URShift | BitAnd | BitOr | BitXor
        | Equals | StrictEquals | LessThan | LessEquals | GreaterThan | GreaterEquals
        | InstanceOf | IsTypeLate | In | AddI | SubtractI | MultiplyI => (2, 1),
        Dup => (1, 2),
        Swap => (2, 2),
        Call => (op.a + 2, 1),
        Construct | ApplyType => (op.a + 1, 1),
        ConstructSuper => (op.a + 1, 0),
        CallStatic | CallMethod => (op.b + 1, 1),
        CallSuper | CallProperty | ConstructProp | CallPropLex => (op.b + 1 + n(), 1),
        CallSuperVoid | CallPropVoid => (op.b + 1 + n(), 0),
        NewArray => (op.a, 1),
        NewObject => (op.a * 2, 1),
        FindPropStrict | FindProperty => (n(), 1),
        GetSuper | GetProperty | GetDescendants | DeleteProperty => (n() + 1, 1),
        SetSuper | SetProperty | InitProperty => (n() + 2, 0),
        SetPropertyLate => (3, 0),
        Li8 | Li16 | Li32 | Lf32 | Lf64 | Sxi1 | Sxi8 | Sxi16 | NewClass | GetSlot | ConvertS
        | EscXElem | EscXAttr | ConvertI | ConvertU | ConvertD | ConvertB | ConvertO
        | CheckFilter | Coerce | CoerceB | CoerceA | CoerceI | CoerceD | CoerceS | AsType
        | CoerceU | CoerceO | Negate | Increment | Decrement | TypeOf | Not | BitNot | IsType
        | IncrementI | DecrementI | NegateI => (1, 1),
    }
}

fn verify_body(abc: &Abc<'_>, body: &Body<'_>, remaining: &mut usize) -> Result<()> {
    if !abc.body(body.method).is_some_and(|b| std::ptr::eq(b, body))
        || body.code.is_empty()
        || body.init_scope > body.max_scope
    {
        return Err("invalid ABC method body".into());
    }
    let signature = &abc.signatures[body.method];
    let locals = 1 + signature.param_types.len() + usize::from(signature.flags & 5 != 0);
    if (body.local_count as usize) < locals {
        return Err("not enough registers for parameters".into());
    }
    let mut ops = Vec::new();
    for op in decode(body.code) {
        let op = op?;
        *remaining = remaining
            .checked_sub(1 + op.cases.len())
            .ok_or("ABC instruction limit")?;
        if !valid_operands(abc, body, &op) {
            return Err(format!(
                "invalid {} operand at 0x{:x}",
                op.code.mnemonic(),
                op.offset
            ));
        }
        ops.push(op);
    }
    let at = |offset: usize| {
        ops.binary_search_by_key(&offset, |op| op.offset)
            .map_err(|_| format!("invalid instruction boundary at 0x{offset:x}"))
    };
    let mut pending = vec![(0, 0u32, 0u32)];
    for ex in &body.exceptions {
        if ex.from >= ex.to
            || body.max_stack == 0
            || abc.pool.multiname(ex.ty).is_err()
            || abc.pool.multiname(ex.name).is_err()
        {
            return Err("invalid exception".into());
        }
        at(ex.from)?;
        if ex.to != body.code.len() {
            at(ex.to)?;
        }
        pending.push((at(ex.target)?, 1, 0));
    }
    let targets = |op: &Op| -> Result<Vec<usize>> {
        let mut out = Vec::new();
        if op.is_branch() || !op.cases.is_empty() {
            out.push(at(op.target().ok_or("invalid branch")?)?);
            for &case in &op.cases {
                out.push(at(op
                    .offset
                    .checked_add_signed(case as isize)
                    .ok_or("invalid switch")?)?);
            }
        }
        Ok(out)
    };
    let mut heights = vec![None; ops.len()];
    while let Some((i, stack, mut scope)) = pending.pop() {
        let op = ops.get(i).ok_or("control flow falls off the end")?;
        if let Some(old) = heights[i] {
            if old != (stack, scope) {
                return Err(format!("incompatible stacks at 0x{:x}", op.offset));
            }
            continue;
        }
        heights[i] = Some((stack, scope));
        let (pop, push) = effect(abc, op);
        let stack = stack.checked_sub(pop).ok_or("operand stack underflow")? + push;
        if stack > body.max_stack {
            return Err("max_stack exceeded".into());
        }
        match op.code {
            Code::PushScope | Code::PushWith => scope += 1,
            Code::PopScope => scope = scope.checked_sub(1).ok_or("scope stack underflow")?,
            Code::GetScopeObject if op.a >= scope => return Err("invalid scope index".into()),
            _ => {}
        }
        if scope > body.max_scope - body.init_scope {
            return Err("max_scope_depth exceeded".into());
        }
        for target in targets(op)? {
            pending.push((target, stack, scope));
        }
        if !matches!(
            op.code,
            Code::Jump | Code::LookupSwitch | Code::ReturnVoid | Code::ReturnValue | Code::Throw
        ) {
            pending.push((i + 1, stack, scope));
        }
    }
    for (op, seen) in ops.iter().zip(heights) {
        if seen.is_none() {
            // ASC can leave a dead jump to the end after a returning switch arm.
            if op.code == Code::Jump && op.target() == Some(body.code.len()) {
                continue;
            }
            targets(op)?;
        }
    }
    Ok(())
}
