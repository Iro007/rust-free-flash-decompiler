use crate::{
    Binary as B, BlockId, Budget, Cast, DecompileError, EdgeKind, IrInstruction as I, Literal,
    MethodIr, Operation as O, Property, Result, Type, Unary as U,
    cfg::Layout,
    identifier,
    ssa::{self, Frame, Local, Method},
};
use rffd_core::avm1::{ActionBlock, ActionOp};
use swf::{
    SwfStr,
    avm1::types::{Action as A, CatchVar, FunctionFlags as Flags, Value},
};

fn invalid(s: &str) -> DecompileError {
    DecompileError::Invalid(s.into())
}

fn locals(blocks: &[ActionBlock<'_>], block: &ActionBlock<'_>, version: u8) -> Result<Vec<Local>> {
    let mut count = 4;
    let mut definitions = Vec::new();
    let mut parent = block.parent;
    let mut depth = 0;
    while let Some((id, index)) = parent {
        let enclosing = blocks.get(id).ok_or_else(|| invalid("missing parent"))?;
        let op = enclosing
            .ops
            .get(index)
            .ok_or_else(|| invalid("missing block definition"))?;
        depth += 1;
        if depth > 129 {
            return Err(DecompileError::Limit("AVM1 parent depth"));
        }
        match &op.action {
            A::DefineFunction2(func) => {
                count = usize::from(func.register_count) + 1;
                for (flag, name) in [
                    (Flags::PRELOAD_THIS, "this"),
                    (Flags::PRELOAD_ARGUMENTS, "arguments"),
                    (Flags::PRELOAD_SUPER, "super"),
                    (Flags::PRELOAD_ROOT, "_root"),
                    (Flags::PRELOAD_PARENT, "_parent"),
                    (Flags::PRELOAD_GLOBAL, "_global"),
                ] {
                    if func.flags.contains(flag) {
                        definitions.push((definitions.len() + 1, name.into()));
                    }
                }
                for p in &func.params {
                    if let Some(reg) = p.register_index {
                        definitions.push((
                            usize::from(reg.get()),
                            identifier(&p.name.to_str_lossy(SwfStr::encoding_for_version(version))),
                        ));
                    }
                }
                break;
            }
            A::DefineFunction(_) => break,
            A::Try(t) if index < enclosing.ops.len() && op.children.start + 1 == block.id => {
                if let Some((CatchVar::Register(reg), _)) = t.catch_body {
                    definitions.push((usize::from(reg), format!("error{reg}")));
                }
            }
            _ => {}
        }
        parent = enclosing.parent;
    }
    let mut locals = (0..count)
        .map(|i| Local {
            name: format!("reg{i}"),
            ty: Type::Any,
            parameter: false,
        })
        .collect::<Vec<_>>();
    for (reg, name) in definitions {
        let local = locals
            .get_mut(reg)
            .ok_or_else(|| invalid("invalid preload register"))?;
        local.name = name;
        local.parameter = true;
    }
    Ok(locals)
}

pub fn lift_avm1(
    blocks: &[ActionBlock<'_>],
    index: usize,
    version: u8,
    budget: &mut Budget,
) -> Result<MethodIr> {
    let block = blocks
        .get(index)
        .ok_or_else(|| invalid("missing action block"))?;
    if let Some(reason) = &block.error {
        return Err(DecompileError::FaultedBytecode {
            method_index: index,
            reason: reason.clone(),
        });
    }
    let layout = Layout::avm1(block, budget)?;
    let method = Method {
        index,
        name: block.name.clone(),
        locals: locals(blocks, block, version)?,
        stack_limit: 65_536,
        scope_limit: 0,
        regions: vec![],
    };
    let mut parents = Vec::new();
    let mut parent = block.parent;
    while let Some((id, at)) = parent {
        let enclosing = blocks.get(id).ok_or_else(|| invalid("missing parent"))?;
        parents.push((enclosing, at));
        if parents.len() > 129 {
            return Err(DecompileError::Limit("constant pool ancestry"));
        }
        parent = enclosing.parent;
    }
    let mut inherited = PoolRef::Empty;
    for (enclosing, at) in parents.into_iter().rev() {
        let outer = Layout::avm1(enclosing, budget)?;
        inherited = *pool_flow(enclosing, &outer, inherited, budget)?
            .get(at)
            .ok_or_else(|| invalid("missing parent instruction"))?;
    }
    let pools = pool_flow(block, &layout, inherited, budget)?;
    ssa::build(layout, method, budget, |frame, range, edges| {
        for i in range {
            let op = &block.ops[i];
            frame.offset = op.offset;
            frame.budget.spend(1)?;
            let pool = match pools[i] {
                PoolRef::At(id, at) => match blocks
                    .get(id)
                    .and_then(|b| b.ops.get(at))
                    .map(|o| &o.action)
                {
                    Some(A::ConstantPool(pool)) => pool.strings.as_slice(),
                    _ => return Err(invalid("invalid constant pool reference")),
                },
                PoolRef::Ambiguous
                    if matches!(&op.action, A::Push(p)
                    if p.values.iter().any(|v| matches!(v, Value::ConstantPool(_)))) =>
                {
                    return Err(DecompileError::Unsupported(format!(
                        "path-dependent AVM1 constant at 0x{:x}",
                        op.offset
                    )));
                }
                _ => &[],
            };
            translate(frame, op, version, pool, edges)?;
        }
        Ok(())
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PoolRef {
    Unreachable,
    Empty,
    At(usize, usize),
    Ambiguous,
}

fn pool_flow(
    block: &ActionBlock<'_>,
    layout: &Layout,
    initial: PoolRef,
    budget: &mut Budget,
) -> Result<Vec<PoolRef>> {
    let mut entries = vec![PoolRef::Unreachable; layout.cfg.blocks.len()];
    let mut pools = vec![PoolRef::Unreachable; block.ops.len()];
    let mut pending = vec![layout.cfg.entry];
    entries[layout.cfg.entry.0] = initial;
    while let Some(id) = pending.pop() {
        let mut pool = entries[id.0];
        let range = layout.ranges[id.0].clone();
        budget.spend(range.len() + layout.cfg.blocks[id.0].successors.len())?;
        for i in range {
            if matches!(block.ops[i].action, A::ConstantPool(_)) {
                pool = PoolRef::At(block.id, i);
            }
            pools[i] = pool;
        }
        for (target, _) in layout.cfg.blocks[id.0].normal_edges() {
            let previous = &mut entries[target.0];
            if *previous == pool || *previous == PoolRef::Ambiguous {
                continue;
            }
            *previous = if *previous == PoolRef::Unreachable {
                pool
            } else {
                PoolRef::Ambiguous
            };
            pending.push(target);
        }
    }
    Ok(pools)
}

fn intrinsic(f: &mut Frame<'_>, name: &str, argc: usize, ty: Type) -> Result<()> {
    let args = f.args(argc)?;
    let op = O::Intrinsic(name.into());
    if ty == Type::Void {
        f.effect(op, args);
        Ok(())
    } else {
        f.value(op, args, ty)
    }
}

fn condition(f: &mut Frame<'_>, version: u8, value: crate::SsaValue) -> Result<crate::SsaValue> {
    if version < 7 {
        f.def(
            O::Cast(Cast::Avm1Condition, Type::Boolean),
            vec![value],
            Type::Boolean,
        )
    } else {
        Ok(value)
    }
}

fn translate(
    f: &mut Frame<'_>,
    op: &ActionOp<'_>,
    version: u8,
    pool: &[&SwfStr],
    edges: &[(BlockId, EdgeKind)],
) -> Result<()> {
    let encoding = SwfStr::encoding_for_version(version);
    let text = |s: &SwfStr| s.to_str_lossy(encoding).into_owned();
    let action = &op.action;
    match action {
        A::End | A::Jump(_) | A::ConstantPool(_) => {}
        A::Push(push) => {
            f.budget.spend(push.values.len())?;
            for v in &push.values {
                let value = match v {
                    Value::Undefined => Literal::Undefined,
                    Value::Null => Literal::Null,
                    Value::Bool(b) => Literal::Bool(*b),
                    Value::Int(i) => Literal::Int(*i),
                    Value::Float(n) => Literal::Number(f64::from(*n)),
                    Value::Double(n) => Literal::Number(*n),
                    Value::Str(s) => Literal::String(text(s)),
                    Value::Register(reg) => {
                        f.push(f.register(u32::from(*reg))?)?;
                        continue;
                    }
                    Value::ConstantPool(index) => {
                        let s = pool
                            .get(usize::from(*index))
                            .ok_or_else(|| invalid("invalid AVM1 constant pool index"))?;
                        Literal::String(text(s))
                    }
                };
                f.literal(value)?;
            }
        }
        A::StoreRegister(s) => {
            let reg = u32::from(s.register);
            let v = f.pop()?;
            f.store(reg, v)?;
            f.push(f.register(reg)?)?;
        }
        A::PushDuplicate => f.push(f.peek()?)?,
        A::StackSwap => f.swap()?,
        A::Pop => {
            let v = f.pop()?;
            f.effect(O::Discard, vec![v]);
        }
        A::Trace => intrinsic(f, "trace", 1, Type::Void)?,
        A::GetVariable | A::Delete2 => {
            let name = f.pop()?;
            if matches!(action, A::Delete2) {
                f.value(O::DeleteVariable, vec![name], Type::Boolean)?;
            } else {
                f.value(O::Variable, vec![name], Type::Any)?;
            }
        }
        A::SetVariable | A::DefineLocal | A::DefineLocal2 => {
            let args = f.args(if matches!(action, A::DefineLocal2) {
                1
            } else {
                2
            })?;
            f.effect(
                if matches!(action, A::SetVariable) {
                    O::SetVariable
                } else {
                    O::DefineVariable
                },
                args,
            );
        }
        A::GetMember | A::GetProperty | A::Delete => {
            let args = f.args(2)?;
            match action {
                A::GetProperty => f.value(O::TimelineProperty, args, Type::Any)?,
                A::Delete => f.value(O::Delete(Property::Dynamic), args, Type::Boolean)?,
                _ => f.value(O::Get(Property::Dynamic), args, Type::Any)?,
            }
        }
        A::SetMember | A::SetProperty => {
            let args = f.args(3)?;
            f.effect(
                if matches!(action, A::SetMember) {
                    O::Set(Property::Dynamic)
                } else {
                    O::SetTimelineProperty
                },
                args,
            );
        }
        A::CallFunction | A::NewObject | A::CallMethod | A::NewMethod => {
            let named = matches!(action, A::CallFunction | A::NewObject);
            let name = f.pop()?;
            let receiver = (!named).then(|| f.pop()).transpose()?;
            let count = f.count()?;
            let mut args = match receiver {
                Some(object) => vec![object, name],
                None => vec![f.def(O::Variable, vec![name], Type::Function)?],
            };
            args.extend(f.args(count)?.into_iter().rev());
            let call = match action {
                A::NewMethod => O::ConstructProperty(Property::Dynamic),
                A::NewObject => O::Construct,
                A::CallMethod => O::CallProperty(Property::Dynamic),
                _ => O::Call,
            };
            f.value(call, args, Type::Any)?;
        }
        A::InitArray | A::InitObject => {
            let n = f.count()?;
            if matches!(action, A::InitArray) {
                let mut args = f.args(n)?;
                args.reverse();
                f.value(O::Array, args, Type::Array)?;
            } else {
                let args = f.args(n.saturating_mul(2))?;
                let values = args
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .rev()
                    .flatten()
                    .copied()
                    .collect();
                f.value(O::Object, values, Type::Object)?;
            }
        }
        A::If(_) => {
            let value = f.pop()?;
            let test = condition(f, version, value)?;
            f.branch(test, edges);
        }
        A::WaitForFrame(_) | A::WaitForFrame2(_) => {
            if let A::WaitForFrame(w) = action {
                f.literal(Literal::Int(i32::from(w.frame) + 1))?;
            }
            let target = f.pop()?;
            let condition = f.def(
                O::Intrinsic("isFrameLoaded".into()),
                vec![target],
                Type::Boolean,
            )?;
            f.branch(condition, edges);
        }
        A::Return => {
            let value = Some(f.pop()?);
            f.instructions.push(I::Return { value });
        }
        A::Throw => {
            let v = f.pop()?;
            f.instructions.push(I::Throw(v));
        }
        A::DefineFunction(_) | A::DefineFunction2(_) => {
            let name = match action {
                A::DefineFunction(f) => text(f.name),
                A::DefineFunction2(f) => text(f.name),
                _ => return Err(invalid("function action")),
            };
            let block = op.children.start;
            if name.is_empty() {
                f.value(O::Closure(block), vec![], Type::Function)?;
            } else {
                f.effect(
                    O::Function {
                        block,
                        name: identifier(&name),
                    },
                    vec![],
                );
            }
        }
        A::With(_) => {
            let value = f.pop()?;
            f.effect(O::With(op.children.start), vec![value]);
        }
        A::Try(t) => {
            let body = op.children.start;
            let catch = t.catch_body.as_ref().map(|(var, _)| {
                let name = match var {
                    CatchVar::Register(i) => format!("error{i}"),
                    CatchVar::Var(s) => identifier(&text(s)),
                };
                (name, body + 1)
            });
            let finally = t
                .finally_body
                .map(|_| body + 1 + usize::from(catch.is_some()));
            f.effect(
                O::Try {
                    body,
                    catch,
                    finally,
                },
                vec![],
            );
        }
        A::NextFrame => intrinsic(f, "nextFrame", 0, Type::Void)?,
        A::PreviousFrame => intrinsic(f, "prevFrame", 0, Type::Void)?,
        A::Play => intrinsic(f, "play", 0, Type::Void)?,
        A::Stop => intrinsic(f, "stop", 0, Type::Void)?,
        A::StopSounds => intrinsic(f, "stopAllSounds", 0, Type::Void)?,
        A::ToggleQuality => intrinsic(f, "toggleHighQuality", 0, Type::Void)?,
        A::GotoFrame(_) | A::GotoFrame2(_) | A::GotoLabel(_) => {
            let (play, scene) = match action {
                A::GotoFrame(g) => {
                    f.literal(Literal::Int(i32::from(g.frame) + 1))?;
                    (false, 0)
                }
                A::GotoLabel(g) => {
                    f.literal(Literal::String(text(g.label)))?;
                    (false, 0)
                }
                A::GotoFrame2(g) => (g.set_playing, g.scene_offset),
                _ => return Err(invalid("frame action")),
            };
            let target = f.pop()?;
            f.effect(O::GotoFrame(play, scene), vec![target]);
        }
        A::GetUrl(a) => {
            f.literal(Literal::String(text(a.url)))?;
            f.literal(Literal::String(text(a.target)))?;
            intrinsic(f, "getURL", 2, Type::Void)?;
        }
        A::GetUrl2(a) => {
            let name = if a.is_load_vars() {
                "loadVariables"
            } else if a.is_target_sprite() {
                "loadMovie"
            } else {
                "getURL"
            };
            intrinsic(f, name, 2, Type::Void)?;
        }
        A::SetTarget(s) => {
            f.literal(Literal::String(text(s.target)))?;
            intrinsic(f, "setTarget", 1, Type::Void)?;
        }
        A::SetTarget2 => intrinsic(f, "setTarget", 1, Type::Void)?,
        A::Call => intrinsic(f, "call", 1, Type::Void)?,
        A::GetTime => intrinsic(f, "getTimer", 0, Type::Number)?,
        A::RandomNumber => intrinsic(f, "random", 1, Type::Number)?,
        A::CloneSprite => intrinsic(f, "duplicateMovieClip", 3, Type::Void)?,
        A::RemoveSprite => intrinsic(f, "removeMovieClip", 1, Type::Void)?,
        A::EndDrag => intrinsic(f, "stopDrag", 0, Type::Void)?,
        A::StartDrag => {
            let target = f.pop()?;
            let lock = f.pop()?;
            let bounds = f.count()?;
            let mut args = vec![target, lock];
            if bounds == 1 {
                args.extend(f.args(4)?);
            }
            f.effect(O::Intrinsic("startDrag".into()), args);
        }
        A::StringLength => intrinsic(f, "length", 1, Type::Number)?,
        A::MBStringLength => intrinsic(f, "mblength", 1, Type::Number)?,
        A::StringExtract => intrinsic(f, "substring", 3, Type::String)?,
        A::MBStringExtract => intrinsic(f, "mbsubstring", 3, Type::String)?,
        A::AsciiToChar => intrinsic(f, "chr", 1, Type::String)?,
        A::MBAsciiToChar => intrinsic(f, "mbchr", 1, Type::String)?,
        A::CharToAscii => intrinsic(f, "ord", 1, Type::Number)?,
        A::MBCharToAscii => intrinsic(f, "mbord", 1, Type::Number)?,
        A::TargetPath => intrinsic(f, "targetPath", 1, Type::String)?,
        A::ToInteger => intrinsic(f, "int", 1, Type::Int)?,
        A::ToNumber | A::ToString => {
            let ty = if matches!(action, A::ToString) {
                Type::String
            } else {
                Type::Number
            };
            let value = f.pop()?;
            f.value(O::Cast(Cast::Convert, ty.clone()), vec![value], ty)?;
        }
        A::Increment | A::Decrement | A::Not | A::TypeOf => {
            let mut v = f.pop()?;
            let (unary, ty) = match action {
                A::Increment => (U::Increment, Type::Number),
                A::Decrement => (U::Decrement, Type::Number),
                A::Not => {
                    v = condition(f, version, v)?;
                    (U::Not, Type::Boolean)
                }
                _ => (U::Avm1TypeOf, Type::String),
            };
            f.value(O::Unary(unary), vec![v], ty)?;
        }
        A::Extends => intrinsic(f, "__extends", 2, Type::Void)?,
        A::ImplementsOp => {
            let class = f.pop()?;
            let n = f.count()?;
            let mut args = vec![class];
            args.extend(f.args(n)?);
            f.effect(O::Intrinsic("__implements".into()), args);
        }
        A::Enumerate | A::Enumerate2 => {
            return Err(DecompileError::Unsupported(
                "AVM1 variable-length enumeration stack".into(),
            ));
        }
        A::Unknown(a) => {
            return Err(DecompileError::Unsupported(format!(
                "AVM1 opcode {:02x}",
                a.opcode
            )));
        }
        _ => {
            let op = match action {
                A::Add | A::Add2 | A::StringAdd => B::Add,
                A::Subtract => B::Sub,
                A::Multiply => B::Mul,
                A::Divide => B::Div,
                A::Modulo => B::Mod,
                A::And => B::And,
                A::Or => B::Or,
                A::Equals | A::Equals2 | A::StringEquals => B::Eq,
                A::StrictEquals => B::StrictEq,
                A::Less | A::Less2 | A::StringLess => B::Lt,
                A::Greater | A::StringGreater => B::Gt,
                A::InstanceOf => B::InstanceOf,
                A::CastOp => B::As,
                A::BitAnd => B::BitAnd,
                A::BitOr => B::BitOr,
                A::BitXor => B::BitXor,
                A::BitLShift => B::Shl,
                A::BitRShift => B::Shr,
                A::BitURShift => B::Ushr,
                _ => return Err(invalid("unknown binary action")),
            };
            let mut args = f.args(2)?;
            if matches!(action, A::And | A::Or) {
                for value in &mut args {
                    *value = condition(f, version, *value)?;
                }
            }
            if matches!(action, A::CastOp) {
                args.reverse();
            }
            if matches!(
                action,
                A::StringAdd
                    | A::StringEquals
                    | A::StringLess
                    | A::StringGreater
                    | A::Add
                    | A::Less
                    | A::Equals
            ) {
                let ty = if matches!(action, A::Add | A::Less | A::Equals) {
                    Type::Number
                } else {
                    Type::String
                };
                for value in &mut args {
                    *value = f.def(O::Cast(Cast::Convert, ty.clone()), vec![*value], ty.clone())?;
                }
            }
            f.value(O::Binary(op), args, Type::Any)?;
        }
    }
    Ok(())
}
