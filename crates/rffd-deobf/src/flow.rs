use crate::PassStats;
use rffd_decompiler::{
    BlockId as Id, Budget, EdgeKind as Edge, IrInstruction as I, Literal, Location, MethodIr,
    Operation as Op, Result, SsaValue, simplify_phis,
};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy)]
struct Known {
    truthy: bool,
    index: Option<i32>,
}

fn known_values(ir: &MethodIr, budget: &mut Budget) -> Result<Vec<Option<Known>>> {
    let mut known = vec![None; ir.value_count()];
    let private = crate::private_registers(ir);
    for id in ir.cfg.dominance(budget)?.order {
        for ins in &ir.cfg.blocks[id.0].instructions {
            budget.spend(1)?;
            let I::Def { dest, expr, .. } = ins else {
                continue;
            };
            known[dest.index()] = match &expr.op {
                Op::Const(c) => Some(Known {
                    truthy: c.truthy(),
                    index: if let Literal::Int(n) = c {
                        Some(*n)
                    } else {
                        None
                    },
                }),
                Op::Copy => expr.args.first().and_then(|arg| known[arg.index()]),
                Op::Store(_) if private => expr.args.first().and_then(|arg| known[arg.index()]),
                _ => None,
            };
        }
    }
    Ok(known)
}

fn prune(ir: &mut MethodIr, budget: &mut Budget, stats: &mut PassStats) -> Result<()> {
    let cfg = &mut ir.cfg;
    let mut reachable = vec![false; cfg.blocks.len()];
    let mut stack = vec![cfg.entry];
    while let Some(id) = stack.pop() {
        if std::mem::replace(&mut reachable[id.0], true) {
            continue;
        }
        let edges = &cfg.blocks[id.0].successors;
        budget.spend(1 + edges.len())?;
        stack.extend(edges.iter().map(|(to, _)| *to));
    }
    let mut ids = vec![None; cfg.blocks.len()];
    let mut next = 0;
    cfg.blocks.retain(|b| {
        if reachable[b.id.0] {
            ids[b.id.0] = Some(Id(next));
            next += 1;
            true
        } else {
            stats.simplified_blocks += 1;
            stats.removed_instructions += b.instructions.len();
            stats.changed = true;
            false
        }
    });
    let remap = |id: Id| ids.get(id.0).copied().flatten();
    cfg.entry = remap(cfg.entry).ok_or("missing entry".to_string())?;
    for block in &mut cfg.blocks {
        block.id = remap(block.id).ok_or("missing block".to_string())?;
        for (to, _) in &mut block.successors {
            *to = remap(*to).ok_or("unreachable successor".to_string())?;
        }
    }
    let pred = cfg.predecessors()?;
    for block in &mut cfg.blocks {
        let mut invalid = false;
        block.instructions.retain_mut(|ins| {
            match ins {
                I::Phi { incoming, .. } => {
                    incoming.retain_mut(|(from, _)| {
                        let Some(id) = remap(*from) else { return false };
                        *from = id;
                        pred[block.id.0].binary_search(&id).is_ok()
                    });
                    invalid |= incoming.is_empty();
                }
                I::Region(region) => {
                    let Some(id) = remap(region.handler) else {
                        return false;
                    };
                    region.handler = id;
                }
                _ => {}
            }
            true
        });
        if invalid {
            return Err("lost all phi inputs".to_string().into());
        }
    }
    let removed = simplify_phis(ir, budget)?;
    stats.removed_instructions += removed;
    stats.changed |= removed != 0;
    Ok(())
}

pub(super) fn simplify(ir: &mut MethodIr, budget: &mut Budget) -> Result<PassStats> {
    let known = known_values(ir, budget)?;
    let mut stats = PassStats::default();
    for block in &mut ir.cfg.blocks {
        let choice = match block.instructions.last() {
            Some(I::Branch(v)) => known[v.index()].and_then(|v| {
                block.successor(if v.truthy {
                    Edge::TrueBranch
                } else {
                    Edge::FalseBranch
                })
            }),
            Some(I::Switch(v)) => known[v.index()].and_then(|v| v.index).and_then(|i| {
                block
                    .successor(Edge::SwitchCase(i))
                    .or_else(|| block.successor(Edge::SwitchDefault))
            }),
            _ => continue,
        };
        let Some(target) = choice else { continue };
        block.instructions.pop();
        block
            .successors
            .retain(|(_, kind)| *kind == Edge::ExceptionHandler);
        block
            .successors
            .insert(0, (target, Edge::UnconditionalJump));
        stats.simplified_blocks += 1;
        stats.removed_instructions += 1;
        stats.changed = true;
    }
    if !ir.instructions().any(|ins| matches!(ins, I::Region(_))) {
        let mut jumps: Vec<_> = ir
            .cfg
            .blocks
            .iter()
            .map(|block| {
                if block.instructions.is_empty()
                    && let [(to, Edge::Fallthrough | Edge::UnconditionalJump)] =
                        block.successors.as_slice()
                    && !ir.cfg.blocks[to.0]
                        .instructions
                        .iter()
                        .any(|i| matches!(i, I::Phi { .. }))
                {
                    *to
                } else {
                    block.id
                }
            })
            .collect();
        for block in &mut ir.cfg.blocks {
            for (to, _) in &mut block.successors {
                let mut next = jumps[to.0];
                let mut left = jumps.len();
                while next != jumps[next.0] && left > 0 {
                    budget.spend(1)?;
                    next = jumps[next.0];
                    left -= 1;
                }
                if next != *to && left > 0 {
                    jumps[to.0] = next;
                    *to = next;
                    stats.changed = true;
                }
            }
        }
    }
    prune(ir, budget, &mut stats)?;
    Ok(stats)
}

fn removable(ins: &I) -> bool {
    match ins {
        I::Phi { .. } => true,
        I::Def { expr, .. } => matches!(
            expr.op,
            Op::Const(_)
                | Op::Copy
                | Op::Kill(_)
                | Op::Scope
                | Op::OuterScope(_)
                | Op::Unary(rffd_decompiler::Unary::Not | rffd_decompiler::Unary::TypeOf)
                | Op::Binary(rffd_decompiler::Binary::StrictEq | rffd_decompiler::Binary::StrictNe)
        ),
        _ => false,
    }
}

pub(super) fn dead_code(ir: &mut MethodIr, budget: &mut Budget) -> Result<PassStats> {
    let mut defs = vec![None; ir.value_count()];
    let mut pure_store = vec![false; defs.len()];
    let mut parameters = HashSet::new();
    for ins in ir.instructions() {
        if let I::Local {
            register,
            parameter: true,
            ..
        } = ins
        {
            parameters.insert(*register);
        }
        if let Some(v) = ins.dest() {
            defs[v.index()] = Some(ins);
        }
    }
    let mut live = vec![false; defs.len()];
    let mut pending = Vec::<SsaValue>::new();
    for ins in ir.instructions() {
        budget.spend(1)?;
        if let I::Def { dest, expr, .. } = ins
            && let Op::Store(reg) = expr.op
            && parameters.contains(&0)
            && !parameters.contains(&reg)
            && let [arg] = expr.args.as_slice()
            && matches!(defs[arg.index()], Some(I::Def {expr, ..}) if matches!(expr.op, Op::Const(_)))
        {
            pure_store[dest.index()] = true;
            continue;
        }
        if !removable(ins) {
            ins.uses(|arg| pending.push(arg));
        }
    }
    while let Some(arg) = pending.pop() {
        budget.spend(1)?;
        if !std::mem::replace(&mut live[arg.index()], true)
            && let Some(def) = defs[arg.index()]
        {
            def.uses(|v| pending.push(v));
        }
    }
    let mut removed = 0;
    for block in &mut ir.cfg.blocks {
        let count = block.instructions.len();
        block.instructions.retain(|ins| {
            ins.dest()
                .is_none_or(|v| live[v.index()] || !pure_store[v.index()] && !removable(ins))
        });
        removed += count - block.instructions.len();
    }
    Ok(PassStats {
        changed: removed > 0,
        removed_instructions: removed,
        ..PassStats::default()
    })
}

struct Dispatcher<'a> {
    ir: &'a MethodIr,
    known: Vec<Option<Known>>,
    parameters: HashSet<u32>,
}

impl Dispatcher<'_> {
    // Follow one known incoming state through a dense switch or a ladder
    // of strict integer comparisons. Never skip an effect or a conversion.
    fn target(
        &self,
        mut from: Id,
        mut at: Id,
        skipped: &mut HashSet<Id>,
        budget: &mut Budget,
    ) -> Result<Option<Id>> {
        use rffd_decompiler::Binary::{StrictEq, StrictNe};
        let mut values = HashMap::<SsaValue, i32>::new();
        let mut seen = HashSet::new();
        while seen.len() < 512 && seen.insert(at) {
            let block = &self.ir.cfg.blocks[at.0];
            budget.spend(1 + block.instructions.len() + block.successors.len())?;
            skipped.insert(at);
            let mut branch = None;
            for ins in &block.instructions {
                let value = |v: &SsaValue| {
                    values
                        .get(v)
                        .copied()
                        .or_else(|| self.known[v.index()]?.index)
                };
                match ins {
                    I::Phi { dest, incoming, .. } => {
                        budget.spend(incoming.len())?;
                        let Some(n) = incoming
                            .iter()
                            .find(|(b, _)| *b == from)
                            .and_then(|(_, arg)| value(arg))
                        else {
                            return Ok(None);
                        };
                        values.insert(*dest, n);
                    }
                    I::Def { dest, expr, .. } => {
                        let n = match (&expr.op, expr.args.as_slice()) {
                            (Op::Const(Literal::Int(n)), []) => Some(*n),
                            (Op::Copy, [arg]) => value(arg),
                            (Op::Store(reg), [arg]) if !self.parameters.contains(reg) => value(arg),
                            (Op::Binary(op @ (StrictEq | StrictNe)), [a, b]) => {
                                let Some((x, y)) = value(a).zip(value(b)) else {
                                    return Ok(None);
                                };
                                branch = Some((*dest, (x == y) == (*op == StrictEq)));
                                continue;
                            }
                            _ => None,
                        };
                        let Some(n) = n else { return Ok(None) };
                        values.insert(*dest, n);
                    }
                    I::Branch(v) if branch.is_some_and(|(test, _)| test == *v) => {}
                    I::Switch(v) => {
                        let Some(n) = value(v) else { return Ok(None) };
                        return Ok(block
                            .successor(Edge::SwitchCase(n))
                            .or_else(|| block.successor(Edge::SwitchDefault)));
                    }
                    _ => return Ok(None),
                }
            }
            let next = match (
                block.instructions.last(),
                branch,
                block.successors.as_slice(),
            ) {
                (Some(I::Branch(_)), Some((_, true)), _) => block.successor(Edge::TrueBranch),
                (Some(I::Branch(_)), Some((_, false)), _) => block.successor(Edge::FalseBranch),
                (_, _, [(next, Edge::Fallthrough | Edge::UnconditionalJump)]) => Some(*next),
                _ => None,
            };
            let Some(next) = next else { return Ok(None) };
            from = at;
            at = next;
        }
        Ok(None)
    }

    fn redirects(
        &self,
        header: Id,
        incoming: &[(Id, SsaValue)],
        budget: &mut Budget,
    ) -> Result<Option<HashMap<Id, Id>>> {
        let mut redirects = HashMap::new();
        let mut skipped = HashSet::new();
        let mut pending = vec![(header, incoming)];
        while let Some((at, inputs)) = pending.pop() {
            budget.spend(1 + inputs.len())?;
            if !skipped.insert(at) && at != header {
                return Ok(None);
            }
            for &(from, value) in inputs {
                let b = &self.ir.cfg.blocks[from.0];
                if !matches!(b.successors.as_slice(), [(next, Edge::UnconditionalJump | Edge::Fallthrough)] if *next == at)
                {
                    return Ok(None);
                }
                if let [I::Phi { dest, incoming, .. }] = b.instructions.as_slice()
                    && *dest == value
                    && from != header
                {
                    pending.push((from, incoming));
                    continue;
                }
                if self.known[value.index()].and_then(|k| k.index).is_none() {
                    return Ok(None);
                }
                let Some(to) = self.target(from, at, &mut skipped, budget)? else {
                    return Ok(None);
                };
                if redirects.insert(from, to).is_some()
                    || self.ir.cfg.blocks[to.0]
                        .instructions
                        .iter()
                        .any(|i| matches!(i, I::Phi { .. }))
                {
                    return Ok(None);
                }
            }
        }
        // Only commit if every skipped node becomes unreachable, and none
        // of its definitions escapes to a surviving block or phi input.
        let cfg = &self.ir.cfg;
        budget.spend(cfg.blocks.len() + self.known.len())?;
        let mut live = vec![false; cfg.blocks.len()];
        let mut stack = vec![cfg.entry];
        while let Some(id) = stack.pop() {
            if skipped.contains(&id) {
                return Ok(None);
            }
            if std::mem::replace(&mut live[id.0], true) {
                continue;
            }
            let edges = &cfg.blocks[id.0].successors;
            budget.spend(1 + edges.len())?;
            if let Some(&next) = redirects.get(&id) {
                stack.push(next);
            } else {
                stack.extend(edges.iter().map(|(id, _)| *id));
            }
        }
        let mut removed = vec![false; self.known.len()];
        for block in &cfg.blocks {
            budget.spend(block.instructions.len())?;
            if !live[block.id.0] {
                for v in block.instructions.iter().filter_map(I::dest) {
                    removed[v.index()] = true;
                }
            }
        }
        for block in &cfg.blocks {
            if !live[block.id.0] {
                continue;
            }
            for ins in &block.instructions {
                let mut invalid = false;
                if let I::Phi { incoming, .. } = ins {
                    invalid = incoming
                        .iter()
                        .any(|(p, v)| live[p.0] && removed[v.index()]);
                } else {
                    ins.uses(|v| invalid |= removed[v.index()]);
                }
                if invalid {
                    return Ok(None);
                }
            }
        }
        Ok(Some(redirects))
    }
}

pub(super) fn unflatten(ir: &mut MethodIr, budget: &mut Budget) -> Result<PassStats> {
    let mut stats = PassStats::default();
    if !ir.instructions().any(|i| matches!(i, I::Switch(_)))
        || ir.instructions().any(|ins| matches!(ins, I::Region(_)))
    {
        return Ok(stats);
    }
    let dispatcher = Dispatcher {
        ir,
        known: known_values(ir, budget)?,
        parameters: ir
            .instructions()
            .filter_map(|i| match i {
                I::Local {
                    register,
                    parameter: true,
                    ..
                } => Some(*register),
                _ => None,
            })
            .collect(),
    };
    let pred = ir.cfg.predecessors()?;
    for b in &ir.cfg.blocks {
        if let Some(I::Phi {
            location: Location::Register(_),
            incoming,
            ..
        }) = b.instructions.first()
            && incoming.len() >= 2
            && pred[b.id.0].len() == incoming.len()
            && let Some(redirects) = dispatcher.redirects(b.id, incoming, budget)?
        {
            for (from, to) in redirects {
                ir.cfg.blocks[from.0].successors[0] = (to, Edge::UnconditionalJump);
            }
            prune(ir, budget, &mut stats)?;
            break;
        }
    }
    Ok(stats)
}
