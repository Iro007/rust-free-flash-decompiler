use crate::{
    Binary, BlockId as Id, Budget, Dominance, IrInstruction as I, Literal, Location, MethodIr,
    Operation as O, Region, Result, SsaValue,
    emit::{Exit, Plan},
    expr::Atom,
};
use std::collections::{HashMap, HashSet};

struct Definitions<'a> {
    defs: HashMap<SsaValue, &'a I>,
    uses: Vec<usize>,
    locals: HashMap<u32, &'a str>,
}

impl<'a> Definitions<'a> {
    fn new(ir: &'a MethodIr) -> Self {
        let mut defs = HashMap::new();
        let mut uses = vec![0; ir.value_count()];
        let mut locals = HashMap::new();
        for ins in ir.instructions() {
            if let Some(dest) = ins.dest() {
                defs.insert(dest, ins);
            }
            if let I::Local { register, name, .. } = ins {
                locals.insert(*register, name.as_str());
            }
            ins.uses(|v| uses[v.index()] += 1);
        }
        Self { defs, uses, locals }
    }

    fn constant(&self, v: SsaValue) -> Option<&'a Literal> {
        if let I::Def { expr, .. } = *self.defs.get(&v)?
            && let O::Const(lit) = &expr.op
        {
            return Some(lit);
        }
        None
    }

    fn register(&self, v: SsaValue) -> Option<u32> {
        match self.defs.get(&v)? {
            I::Local { register, .. }
            | I::Phi {
                location: Location::Register(register),
                ..
            } => Some(*register),
            I::Def { expr, .. } => match expr.op {
                O::Store(r) => Some(r),
                _ => None,
            },
            _ => None,
        }
    }

    fn selectors(&self, index: SsaValue) -> Option<HashMap<Id, i32>> {
        let I::Phi {
            incoming,
            location: Location::Stack(_),
            ..
        } = self.defs.get(&index)?
        else {
            return None;
        };
        if self.uses[index.index()] != 1 {
            return None;
        }
        incoming
            .iter()
            .map(|&(from, value)| {
                let Literal::Int(n) = self.constant(value)? else {
                    return None;
                };
                Some((from, *n))
            })
            .collect()
    }
}

// Some compilers lower source-level cases to a ladder of strict comparisons,
// then switch on a dense integer selector rather than the original operand.
pub(crate) fn switches(
    ir: &MethodIr,
    dom: &Dominance,
    pred: &[Vec<Id>],
    plan: &mut Plan,
    budget: &mut Budget,
) -> Result<HashSet<Id>> {
    let mut consumed = HashSet::new();
    if !plan.regions.is_empty() || !ir.instructions().any(|i| matches!(i, I::Switch(_))) {
        return Ok(consumed);
    }
    let defs = Definitions::new(ir);
    for &id in &dom.order {
        let Some(I::Switch(index)) = ir.cfg.blocks[id.0].instructions.last() else {
            continue;
        };
        let Some(first) = dom.immediate[id.0] else {
            continue;
        };
        let Some(selectors) = defs.selectors(*index) else {
            continue;
        };
        budget.spend(1 + selectors.len())?;
        let pattern = Ladder {
            ir,
            pred,
            plan,
            defs: &defs,
            id,
            selectors,
        };
        if let Some((test, arms, skipped)) = pattern.recover(first) {
            plan.code[first.0].exit = Exit::Jump(id);
            plan.code[id.0].exit = Exit::Switch { test, arms };
            plan.declarations.remove(&format!("__rffd_join{}", index.0));
            consumed.extend(skipped);
        }
    }
    Ok(consumed)
}

type Switch = (Atom, Vec<(Option<String>, Id)>, HashSet<Id>);

struct Ladder<'a> {
    ir: &'a MethodIr,
    pred: &'a [Vec<Id>],
    plan: &'a Plan,
    defs: &'a Definitions<'a>,
    id: Id,
    selectors: HashMap<Id, i32>,
}

impl Ladder<'_> {
    fn recover(&self, first: Id) -> Option<Switch> {
        let Exit::Switch { arms, .. } = &self.plan.code[self.id.0].exit else {
            return None;
        };
        if !self.plan.code[self.id.0].lines.is_empty() {
            return None;
        }
        let targets = arms
            .iter()
            .map(|(label, to)| (label.as_deref(), *to))
            .collect::<HashMap<_, _>>();
        let target = |block: Id| {
            let code = &self.plan.code[block.0];
            if !code.lines.is_empty()
                || !matches!(code.exit, Exit::Jump(t) if t == self.id)
                || self.pred[block.0].len() != 1
                || self.plan.moves.get(&(block, self.id))?.len() != 1
            {
                return None;
            }
            let index = self.selectors.get(&block)?.to_string();
            targets
                .get(&Some(index.as_str()))
                .or_else(|| targets.get(&None))
                .copied()
        };
        let mut at = first;
        let mut skipped = HashSet::new();
        let mut subject = None;
        let mut result = Vec::new();
        loop {
            if at == first && !skipped.is_empty() {
                return None;
            }
            if at != first
                && (self.pred[at.0].len() != 1
                    || !skipped.insert(at)
                    || !self.plan.code[at.0].lines.is_empty())
            {
                return None;
            }
            if let Exit::Jump(next) = self.plan.code[at.0].exit
                && at != first
                && !self.plan.moves.contains_key(&(at, next))
            {
                result.push((None, target(next)?));
                skipped.insert(next);
                break;
            }
            let Exit::Branch { yes, no, .. } = self.plan.code[at.0].exit else {
                return None;
            };
            if self.plan.moves.contains_key(&(at, yes)) || self.plan.moves.contains_key(&(at, no)) {
                return None;
            }
            let I::Branch(v) = self.ir.cfg.blocks[at.0].instructions.last()? else {
                return None;
            };
            if let Some(Literal::Bool(b)) = self.defs.constant(*v) {
                result.push((None, target(if *b { yes } else { no })?));
                target(if *b { no } else { yes })?;
                skipped.extend([yes, no]);
                break;
            }
            let I::Def { expr, .. } = self.defs.defs.get(v)? else {
                return None;
            };
            let (hit, miss) = match expr.op {
                O::Binary(Binary::StrictNe) => (no, yes),
                O::Binary(Binary::StrictEq) => (yes, no),
                _ => return None,
            };
            let &[a, b] = expr.args.as_slice() else {
                return None;
            };
            let (lit, operand) = if let Some(lit) = self.defs.constant(a) {
                (lit, b)
            } else {
                (self.defs.constant(b)?, a)
            };
            if subject.replace(operand).is_some_and(|old| old != operand) || !skipped.insert(hit) {
                return None;
            }
            result.push((Some(lit.source()), target(hit)?));
            if let Some(other) = target(miss) {
                result.push((None, other));
                skipped.insert(miss);
                break;
            }
            at = miss;
        }
        if self.selectors.keys().any(|k| !skipped.contains(k)) {
            return None;
        }
        let reg = self.defs.register(subject?)?;
        Some((Atom::new(*self.defs.locals.get(&reg)?), result, skipped))
    }
}

pub(crate) struct Cleanup {
    pub dispatch: Id,
    pub after: Id,
    pub consumed: HashSet<Id>,
    returns: Vec<(Id, Option<String>)>,
    selector: SsaValue,
    incoming: Vec<Id>,
}

impl Cleanup {
    // A catch-all saves the exception and enters a shared finally block with
    // a unique reason code. Verify the rethrow and all return stubs before
    // replacing the dispatch; a user-written catch-all alone isn't sufficient.
    pub fn recognize(ir: &MethodIr, region: &Region, budget: &mut Budget) -> Result<Option<Self>> {
        if !region.catch_all {
            return Ok(None);
        }
        budget.spend(ir.value_count() + ir.cfg.blocks.len())?;
        let defs = Definitions::new(ir);
        Ok(Self::analyze(ir, region, &defs))
    }

    fn analyze(ir: &MethodIr, region: &Region, defs: &Definitions<'_>) -> Option<Self> {
        let handler = &ir.cfg.blocks[region.handler.0];
        let mut edges = handler.normal_edges();
        let (dispatch, _) = edges.next()?;
        if edges.next().is_some() {
            return None;
        }
        let cleanup = &ir.cfg.blocks[dispatch.0];
        let &I::Switch(selector) = cleanup.instructions.last()? else {
            return None;
        };
        let selectors = defs.selectors(selector)?;
        let exception_case = *selectors.get(&region.handler)?;
        let mut exception = None;
        let mut saved = None;
        for i in &handler.instructions {
            match i {
                I::Def { dest, expr, .. } => match expr.op {
                    O::Caught(_) => exception = Some(*dest),
                    O::Store(reg) if expr.args.first().copied() == exception => {
                        saved = Some((reg, *dest))
                    }
                    O::Store(_) | O::Kill(_) | O::CatchScope(_) | O::Const(_) => {}
                    _ => return None,
                },
                I::Effect { expr, .. } if matches!(expr.op, O::PushScope | O::PopWith) => {}
                I::Phi { .. } => {}
                _ => return None,
            }
        }
        let (saved_reg, saved_value) = saved?;
        let mut after = None;
        let mut cases = HashMap::new();
        for (target, kind) in cleanup.normal_edges() {
            match kind {
                crate::EdgeKind::SwitchCase(n) => {
                    cases.insert(n, target);
                }
                crate::EdgeKind::SwitchDefault => after = Some(target),
                _ => return None,
            }
        }
        let mut consumed = HashSet::from([region.handler, dispatch]);
        let mut returns = Vec::new();
        for (&from, &reason) in &selectors {
            if reason == -1 && from != region.handler {
                continue;
            }
            let block = &ir.cfg.blocks[from.0];
            if block.normal_edges().count() != 1 {
                return None;
            }
            let mut at = *cases.get(&reason)?;
            let mut copies = HashMap::new();
            let (throw, value) = loop {
                if !consumed.insert(at) {
                    return None;
                }
                let pad = &ir.cfg.blocks[at.0];
                let mut exit = None;
                for ins in &pad.instructions {
                    match ins {
                        I::Def { dest, expr, .. } if expr.op == O::Copy => {
                            copies.insert(*dest, *expr.args.first()?);
                        }
                        I::Def { expr, .. } if matches!(expr.op, O::Kill(_)) => {}
                        I::Throw(v) => exit = Some((true, Some(*v))),
                        I::Return { value } => exit = Some((false, *value)),
                        _ => return None,
                    }
                }
                if let Some(exit) = exit {
                    break exit;
                }
                let mut next = pad.normal_edges();
                at = next.next()?.0;
                if next.next().is_some() {
                    return None;
                }
            };
            if throw != (from == region.handler) || throw != (reason == exception_case) {
                return None;
            }
            let mut result = None;
            if let Some(v) = value {
                let original = copies.get(&v).copied().unwrap_or(v);
                let I::Phi {
                    location: Location::Register(reg),
                    incoming,
                    ..
                } = defs.defs.get(&original)?
                else {
                    return None;
                };
                let source = incoming.iter().find(|(id, _)| id == &from)?.1;
                if defs.register(source)? != *reg
                    || throw && (*reg, source) != (saved_reg, saved_value)
                {
                    return None;
                }
                result = Some(defs.locals.get(reg)?.to_string());
            }
            if !throw {
                returns.push((from, result));
            }
        }
        Some(Self {
            dispatch,
            after: after?,
            consumed,
            returns,
            selector,
            incoming: selectors.into_keys().collect(),
        })
    }

    pub fn apply(&self, plan: &mut Plan) {
        let name = format!("__rffd_join{}", self.selector.0);
        plan.declarations.remove(&name);
        for &from in &self.incoming {
            if let Some(moves) = plan.moves.get_mut(&(from, self.dispatch)) {
                moves.retain(|(target, _)| target != &name);
            }
        }
        for (id, value) in &self.returns {
            plan.code[id.0].exit = Exit::Return(value.clone());
        }
    }
}
