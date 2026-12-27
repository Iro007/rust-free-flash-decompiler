use crate::PassStats;
use rffd_decompiler::{
    Binary as B, Budget, Cast, Expr, IrInstruction as I, Literal as L, MethodIr, Operation as O,
    Result, SsaValue, Type, Unary as U,
};
use std::rc::Rc;

type Values = Vec<Option<Rc<L>>>;

fn number(lit: &L) -> Option<f64> {
    match lit {
        L::Int(n) => Some(f64::from(*n)),
        L::Uint(n) => Some(f64::from(*n)),
        L::Number(n) => Some(*n),
        _ => None,
    }
}

fn integer(lit: &L) -> Option<i32> {
    let n = number(lit)?;
    Some(if n.is_finite() {
        (n.trunc() % 4294967296.0) as i64 as i32
    } else {
        0
    })
}

fn unary(op: U, arg: &L) -> Option<L> {
    Some(match op {
        U::Not => L::Bool(!arg.truthy()),
        U::Neg => L::Number(-number(arg)?),
        U::NegInt => L::Int(integer(arg)?.wrapping_neg()),
        U::BitNot => L::Int(!integer(arg)?),
        U::Increment => L::Number(number(arg)? + 1.),
        U::Decrement => L::Number(number(arg)? - 1.),
        U::IncrementInt => L::Int(integer(arg)?.wrapping_add(1)),
        U::DecrementInt => L::Int(integer(arg)?.wrapping_sub(1)),
        U::TypeOf | U::Avm1TypeOf => L::String(
            match arg {
                L::Undefined => "undefined",
                L::Null if op == U::Avm1TypeOf => "null",
                L::Null => "object",
                L::Bool(_) => "boolean",
                L::String(_) => "string",
                _ => "number",
            }
            .into(),
        ),
    })
}

fn binary(op: B, lhs: &L, rhs: &L) -> Option<L> {
    use B::*;
    if matches!(op, Eq | Ne | StrictEq | StrictNe) {
        let equal = match (number(lhs), number(rhs)) {
            (Some(a), Some(b)) => a == b,
            _ if std::mem::discriminant(lhs) == std::mem::discriminant(rhs) => lhs == rhs,
            _ if matches!(op, StrictEq | StrictNe) => false,
            _ => return None,
        };
        return Some(L::Bool(equal != matches!(op, Ne | StrictNe)));
    }
    if let (L::String(a), L::String(b)) = (lhs, rhs) {
        return Some(match op {
            Add => L::String(format!("{a}{b}")),
            Lt => L::Bool(a.encode_utf16().lt(b.encode_utf16())),
            Le => L::Bool(a.encode_utf16().le(b.encode_utf16())),
            Gt => L::Bool(a.encode_utf16().gt(b.encode_utf16())),
            Ge => L::Bool(a.encode_utf16().ge(b.encode_utf16())),
            _ => return None,
        });
    }
    if let (L::Bool(a), L::Bool(b)) = (lhs, rhs) {
        return match op {
            And => Some(L::Bool(*a && *b)),
            Or => Some(L::Bool(*a || *b)),
            _ => None,
        };
    }
    let (a, b) = (number(lhs)?, number(rhs)?);
    let (x, y) = (integer(lhs)?, integer(rhs)?);
    Some(match op {
        Add => L::Number(a + b),
        Sub => L::Number(a - b),
        Mul => L::Number(a * b),
        Div if b != 0.0 => L::Number(a / b),
        Mod if b != 0.0 => L::Number(a % b),
        AddInt => L::Int(x.wrapping_add(y)),
        SubInt => L::Int(x.wrapping_sub(y)),
        MulInt => L::Int(x.wrapping_mul(y)),
        BitAnd => L::Int(x & y),
        BitOr => L::Int(x | y),
        BitXor => L::Int(x ^ y),
        Shl => L::Int(x.wrapping_shl(y as u32)),
        Shr => L::Int(x.wrapping_shr(y as u32)),
        Ushr => L::Uint((x as u32).wrapping_shr(y as u32)),
        Lt => L::Bool(a < b),
        Le => L::Bool(a <= b),
        Gt => L::Bool(a > b),
        Ge => L::Bool(a >= b),
        _ => return None,
    })
}

fn evaluate(expr: &Expr, values: &Values, budget: &mut Budget) -> Result<Option<L>> {
    let value = |v: &SsaValue| values[v.index()].as_deref();
    let mut bytes = 0;
    for arg in &expr.args {
        if let Some(L::String(s)) = value(arg) {
            bytes += s.len();
        }
    }
    budget.spend(1 + bytes / 16)?;
    if matches!(expr.op, O::Cast(_, Type::String)) {
        budget.text(bytes)?;
    }
    let result = match (&expr.op, expr.args.as_slice()) {
        (O::Unary(op), [a]) => value(a).and_then(|arg| unary(*op, arg)),
        (O::Binary(op), [a, b]) => {
            if *op == B::Add && bytes > 0 {
                budget.text(bytes)?;
            }
            value(a).zip(value(b)).and_then(|(a, b)| binary(*op, a, b))
        }
        (O::Cast(Cast::Avm1Condition, Type::Boolean), [a]) => value(a).and_then(|arg| {
            match arg {
                L::String(s) if s.is_empty() || s == "0" => Some(L::Bool(false)),
                L::String(s) if !s.starts_with('0') && s.bytes().all(|c| c.is_ascii_digit()) => {
                    s.parse::<u32>().ok().map(|v| L::Bool(v != 0))
                }
                // Other spellings depend on the version's number parser.
                L::String(_) => None,
                _ => Some(L::Bool(arg.truthy())),
            }
        }),
        (O::Cast(Cast::Convert | Cast::Coerce, ty), [a]) => value(a).and_then(|arg| match ty {
            Type::Int => integer(arg).map(L::Int),
            Type::Uint => integer(arg).map(|n| L::Uint(n as u32)),
            Type::Number => number(arg).map(L::Number),
            Type::Boolean => Some(L::Bool(arg.truthy())),
            Type::String if matches!(arg, L::String(_)) => Some(arg.clone()),
            _ => None,
        }),
        _ => None,
    };
    Ok(result.filter(|lit| !matches!(lit, L::Number(n) if !n.is_finite())))
}

fn identity(expr: &Expr, values: &Values, types: &[Type]) -> Option<SsaValue> {
    let (O::Binary(op), &[a, b]) = (&expr.op, expr.args.as_slice()) else {
        return None;
    };
    if types[a.index()] != Type::Int {
        return None;
    }
    match (op, values[b.index()].as_deref()?) {
        (B::AddInt | B::SubInt | B::BitOr | B::BitXor | B::Shl | B::Shr, L::Int(0))
        | (B::BitAnd, L::Int(-1))
        | (B::MulInt, L::Int(1)) => Some(a),
        _ => None,
    }
}

pub(super) fn fold(ir: &mut MethodIr, budget: &mut Budget) -> Result<PassStats> {
    let mut stats = PassStats::default();
    let private = crate::private_registers(ir);
    let mut values = vec![None::<Rc<L>>; ir.value_count()];
    let mut types = vec![Type::Any; values.len()];
    for id in ir.cfg.dominance(budget)?.order {
        for ins in &mut ir.cfg.blocks[id.0].instructions {
            budget.spend(1)?;
            if let Some(v) = ins.dest()
                && let Some(ty) = ins.ty()
            {
                types[v.index()] = ty.clone();
            }
            let I::Def { dest, expr, ty, .. } = ins else {
                continue;
            };
            if (matches!(expr.op, O::Store(_)) && private || expr.op == O::Copy)
                && let [arg] = expr.args.as_slice()
            {
                values[dest.index()] = values[arg.index()].clone();
                continue;
            }
            if let O::Const(literal) = &expr.op {
                values[dest.index()] = Some(Rc::new(literal.clone()));
                continue;
            }
            if let Some(result) = evaluate(expr, &values, budget)? {
                *ty = result.ty();
                types[dest.index()] = ty.clone();
                values[dest.index()] = Some(Rc::new(result.clone()));
                expr.op = O::Const(result);
                expr.args.clear();
            } else if let Some(arg) = identity(expr, &values, &types) {
                expr.op = O::Copy;
                expr.args = vec![arg];
            } else {
                continue;
            }
            stats.folded_values += 1;
            stats.changed = true;
        }
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primitive_boundaries() {
        assert_eq!(
            binary(B::AddInt, &L::Int(i32::MAX), &L::Int(1)),
            Some(L::Int(i32::MIN))
        );
        assert_eq!(
            binary(B::Ushr, &L::Int(-1), &L::Int(32)),
            Some(L::Uint(u32::MAX))
        );
        assert_eq!(
            binary(B::StrictEq, &L::Number(f64::NAN), &L::Number(f64::NAN)),
            Some(L::Bool(false))
        );
        assert_eq!(binary(B::Eq, &L::Undefined, &L::Null), None);
        assert_eq!(binary(B::Eq, &L::String("3".into()), &L::Int(3)), None);
        assert_eq!(integer(&L::Number(4294967297.9)), Some(1));
        assert_eq!(integer(&L::Number(-4294967297.9)), Some(-1));
        assert_eq!(integer(&L::Number(f64::NAN)), Some(0));
    }
}
