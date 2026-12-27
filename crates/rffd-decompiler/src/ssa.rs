use crate::{
    BlockId, Budget, DecompileError, EdgeKind, Expr, IrInstruction as I, Literal, Location,
    MethodIr, Operation as O, Region, Result, SsaValue, Type, cfg::Layout,
};
use std::{
    collections::{HashMap, VecDeque},
    ops::Range,
};

#[derive(Default, Clone)]
struct State {
    registers: Vec<SsaValue>,
    stack: Vec<SsaValue>,
    scopes: Vec<SsaValue>,
}

impl State {
    fn slot(&self, loc: Location) -> Option<SsaValue> {
        match loc {
            Location::Register(i) => self.registers.get(i as usize),
            Location::Stack(i) => self.stack.get(i),
            Location::Scope(i) => self.scopes.get(i),
        }
        .copied()
    }
}

pub(crate) struct Local {
    pub name: String,
    pub ty: Type,
    pub parameter: bool,
}

pub(crate) struct Frame<'a> {
    pub budget: &'a mut Budget,
    pub offset: usize,
    pub instructions: Vec<I>,
    state: State,
    next: u32,
    constants: HashMap<SsaValue, u32>,
    pub stack_limit: usize,
    pub scope_limit: usize,
}

impl Frame<'_> {
    fn allocate(&mut self) -> Result<SsaValue> {
        if self.next as usize >= self.budget.limits().values || self.next == u32::MAX {
            return Err(DecompileError::Limit("SSA value count"));
        }
        self.next += 1;
        Ok(SsaValue(self.next - 1))
    }

    pub fn def(&mut self, op: O, args: Vec<SsaValue>, ty: Type) -> Result<SsaValue> {
        if let Type::Named(name) = &ty {
            self.budget.text(name.len())?;
        }
        let dest = self.allocate()?;
        match &op {
            O::Const(Literal::Bool(b)) => {
                self.constants.insert(dest, u32::from(*b));
            }
            O::Const(Literal::Int(n)) if *n >= 0 => {
                self.constants.insert(dest, *n as u32);
            }
            O::Const(Literal::Uint(n)) => {
                self.constants.insert(dest, *n);
            }
            O::Const(Literal::Number(n)) if *n >= 0. && n.fract() == 0. => {
                self.constants.insert(dest, *n as u32);
            }
            O::Store(_) | O::Copy => {
                if let Some(&count) = args.first().and_then(|v| self.constants.get(v)) {
                    self.constants.insert(dest, count);
                }
            }
            _ => {}
        }
        self.instructions.push(I::Def {
            offset: self.offset,
            dest,
            ty,
            expr: Expr { op, args },
        });
        Ok(dest)
    }

    pub fn effect(&mut self, op: O, args: Vec<SsaValue>) {
        self.instructions.push(I::Effect {
            offset: self.offset,
            expr: Expr { op, args },
        });
    }

    pub fn push(&mut self, v: SsaValue) -> Result<()> {
        if self.state.stack.len() >= self.stack_limit {
            return Err(DecompileError::Invalid(format!(
                "stack overflow at 0x{:x}",
                self.offset
            )));
        }
        self.state.stack.push(v);
        Ok(())
    }

    pub fn value(&mut self, op: O, args: Vec<SsaValue>, ty: Type) -> Result<()> {
        let dest = self.def(op, args, ty)?;
        self.push(dest)
    }

    pub fn literal(&mut self, literal: Literal) -> Result<()> {
        if let Literal::String(s) = &literal {
            self.budget.text(s.len())?;
        }
        let ty = literal.ty();
        self.value(O::Const(literal), vec![], ty)
    }

    pub fn pop(&mut self) -> Result<SsaValue> {
        self.state.stack.pop().ok_or_else(|| {
            DecompileError::Invalid(format!("stack underflow at 0x{:x}", self.offset))
        })
    }

    pub fn peek(&self) -> Result<SsaValue> {
        self.state
            .stack
            .last()
            .copied()
            .ok_or_else(|| DecompileError::Invalid(format!("empty stack at 0x{:x}", self.offset)))
    }

    pub fn swap(&mut self) -> Result<()> {
        let a = self.pop()?;
        let b = self.pop()?;
        self.push(a)?;
        self.push(b)
    }

    pub fn args(&mut self, count: usize) -> Result<Vec<SsaValue>> {
        let start = self.state.stack.len().checked_sub(count).ok_or_else(|| {
            DecompileError::Invalid(format!("insufficient arguments at 0x{:x}", self.offset))
        })?;
        self.budget.spend(count)?;
        Ok(self.state.stack.split_off(start))
    }

    pub fn count(&mut self) -> Result<usize> {
        let value = self.pop()?;
        self.constants
            .get(&value)
            .map(|&n| n as usize)
            .ok_or_else(|| DecompileError::Unsupported("dynamic AVM1 argument count".into()))
    }

    pub fn register(&self, reg: u32) -> Result<SsaValue> {
        self.state
            .registers
            .get(reg as usize)
            .copied()
            .ok_or_else(|| {
                DecompileError::Invalid(format!("unknown register {reg} at 0x{:x}", self.offset))
            })
    }

    pub fn store(&mut self, reg: u32, value: SsaValue) -> Result<()> {
        self.snapshot(reg)?;
        let dest = self.def(O::Store(reg), vec![value], Type::Any)?;
        self.state.registers[reg as usize] = dest;
        Ok(())
    }

    pub fn kill(&mut self, reg: u32) -> Result<()> {
        self.snapshot(reg)?;
        let dest = self.def(O::Kill(reg), vec![], Type::Any)?;
        self.state.registers[reg as usize] = dest;
        Ok(())
    }

    fn snapshot(&mut self, reg: u32) -> Result<()> {
        let previous = self.register(reg)?;
        self.budget.spend(self.state.stack.len())?;
        if self.state.stack.contains(&previous) {
            let old = self.def(O::Copy, vec![previous], Type::Any)?;
            for slot in &mut self.state.stack {
                if *slot == previous {
                    *slot = old;
                }
            }
        }
        Ok(())
    }

    pub fn has_next(&mut self, object: u32, index: u32) -> Result<()> {
        let args = vec![self.register(object)?, self.register(index)?];
        let test = self.def(O::HasNext(object, index), args, Type::Boolean)?;
        self.state.registers[object as usize] =
            self.def(O::EnumerationObject(object), vec![test], Type::Object)?;
        self.state.registers[index as usize] =
            self.def(O::EnumerationIndex(index), vec![test], Type::Int)?;
        self.push(test)
    }

    pub fn push_scope(&mut self) -> Result<()> {
        if self.state.scopes.len() >= self.scope_limit {
            return Err(DecompileError::Limit("scope depth"));
        }
        let scope = self.pop()?;
        self.state.scopes.push(scope);
        Ok(())
    }

    pub fn pop_scope(&mut self) -> Result<()> {
        self.state
            .scopes
            .pop()
            .ok_or_else(|| DecompileError::Invalid("scope underflow".into()))?;
        Ok(())
    }

    pub fn scope(&self, i: usize) -> Result<SsaValue> {
        self.state
            .scopes
            .get(i)
            .copied()
            .ok_or_else(|| DecompileError::Invalid("scope index".into()))
    }

    pub fn branch(&mut self, condition: SsaValue, edges: &[(BlockId, EdgeKind)]) {
        if edges.iter().any(|&(_, k)| k == EdgeKind::TrueBranch) {
            self.instructions.push(I::Branch(condition));
        } else {
            self.effect(O::Discard, vec![condition]);
        }
    }

    fn merge_slot(&mut self, location: Location) -> Result<SsaValue> {
        let dest = self.allocate()?;
        self.instructions.push(I::Phi {
            dest,
            location,
            ty: Type::Any,
            incoming: vec![],
        });
        Ok(dest)
    }

    fn begin_join(&mut self) -> Result<()> {
        for i in 0..self.state.registers.len() {
            self.state.registers[i] = self.merge_slot(Location::Register(i as u32))?;
        }
        for i in 0..self.state.stack.len() {
            self.state.stack[i] = self.merge_slot(Location::Stack(i))?;
        }
        for i in 0..self.state.scopes.len() {
            self.state.scopes[i] = self.merge_slot(Location::Scope(i))?;
        }
        Ok(())
    }
}

pub(crate) struct Method {
    pub index: usize,
    pub name: String,
    pub locals: Vec<Local>,
    pub stack_limit: usize,
    pub scope_limit: usize,
    pub regions: Vec<Region>,
}

/// Allocate provisional phis at joins in reverse postorder, then fill their
/// inputs after back-edges have been visited. Remove trivial phis transitively.
pub(crate) fn build(
    layout: Layout,
    method: Method,
    budget: &mut Budget,
    mut translate: impl FnMut(&mut Frame<'_>, Range<usize>, &[(BlockId, EdgeKind)]) -> Result<()>,
) -> Result<MethodIr> {
    let Layout {
        mut cfg, ranges, ..
    } = layout;
    let dom = cfg.dominance(budget)?;
    let mut pred = cfg.predecessors()?;
    for ps in &mut pred {
        ps.retain(|&p| dom.dominates(cfg.entry, p));
    }
    let mut ends = vec![None::<State>; cfg.blocks.len()];
    let mut exceptional = vec![None::<State>; cfg.blocks.len()];
    let mut frame = Frame {
        budget,
        state: State::default(),
        instructions: vec![],
        offset: 0,
        next: 0,
        constants: HashMap::new(),
        stack_limit: method.stack_limit.min(65_536),
        scope_limit: method.scope_limit.min(4096),
    };
    let mut handlers = HashMap::new();
    for region in method.regions {
        handlers
            .entry(region.handler)
            .or_insert_with(|| (region.name.clone(), region.ty.clone()));
        frame.instructions.push(I::Region(region));
    }
    for (i, local) in method.locals.into_iter().enumerate() {
        let dest = frame.allocate()?;
        frame.state.registers.push(dest);
        frame.instructions.push(I::Local {
            dest,
            register: i as u32,
            name: local.name,
            ty: local.ty,
            parameter: local.parameter,
        });
    }
    for id in dom.order {
        let i = id.0;
        let block = &mut cfg.blocks[i];
        frame.offset = block.start_offset;
        let handler = handlers.get(&id);
        if id != cfg.entry {
            let incoming = if handler.is_some() {
                &exceptional
            } else {
                &ends
            };
            let Some(initial) = pred[i].iter().find_map(|p| incoming[p.0].as_ref()) else {
                return Err(DecompileError::CfgError("no dominating predecessor".into()));
            };
            let width = initial.registers.len() + initial.stack.len() + initial.scopes.len();
            frame
                .budget
                .spend((width + 1).saturating_mul(pred[i].len()))?;
            frame.state = initial.clone();
            if pred[i].len() > 1 {
                frame.begin_join()?;
            }
            if let Some((name, ty)) = handler {
                frame.value(O::Caught(name.clone()), vec![], ty.clone())?;
            }
        }
        // Protected blocks end at each local write. If an instruction throws,
        // that final write has not committed and the operand stack is discarded.
        if block.successor(EdgeKind::ExceptionHandler).is_some() {
            frame.budget.spend(frame.state.registers.len())?;
            exceptional[i] = Some(State {
                registers: frame.state.registers.clone(),
                ..State::default()
            });
        }
        translate(&mut frame, ranges[i].clone(), &block.successors)?;
        block.instructions = std::mem::take(&mut frame.instructions);
        ends[i] = Some(std::mem::take(&mut frame.state));
    }
    for block in &mut cfg.blocks {
        let id = block.id;
        if ends[id.0].is_none() {
            continue;
        }
        let mut dimensions = None;
        let inputs = if handlers.contains_key(&id) {
            &exceptional
        } else {
            &ends
        };
        for &p in &pred[id.0] {
            let Some(state) = &inputs[p.0] else { continue };
            let sizes = (state.stack.len(), state.scopes.len());
            if !handlers.contains_key(&id)
                && dimensions.replace(sizes).is_some_and(|dims| dims != sizes)
            {
                return Err(DecompileError::Invalid(format!(
                    "incompatible stacks at 0x{:x}",
                    block.start_offset
                )));
            }
            for ins in &mut block.instructions {
                let I::Phi {
                    location, incoming, ..
                } = ins
                else {
                    break;
                };
                let arg = state
                    .slot(*location)
                    .ok_or_else(|| DecompileError::Invalid("missing phi input".into()))?;
                incoming.push((p, arg));
            }
        }
    }
    let mut ir = MethodIr {
        method_index: method.index,
        name: method.name,
        cfg,
        is_ssa: true,
    };
    simplify_phis(&mut ir, budget)?;
    infer_types(&mut ir, budget)?;
    ir.validate()?;
    Ok(ir)
}

pub fn simplify_phis(ir: &mut MethodIr, budget: &mut Budget) -> Result<usize> {
    let n = ir.value_count();
    if n > budget.limits().values {
        return Err(DecompileError::Limit("values"));
    }
    let mut replace = (0..n as u32).map(SsaValue).collect::<Vec<_>>();
    let mut aliases = vec![None; n];
    for ins in ir.instructions() {
        if let I::Def { dest, expr, .. } = ins
            && matches!(expr.op, O::Store(_) | O::Copy)
        {
            aliases[dest.index()] = expr.args.first().copied();
        }
    }
    let mut removed = 0;
    loop {
        let mut changed = 0;
        for ins in ir.instructions() {
            budget.spend(1)?;
            let I::Phi {
                dest,
                incoming,
                location,
                ..
            } = ins
            else {
                continue;
            };
            if replace[dest.index()] != *dest {
                continue;
            }
            budget.spend(incoming.len())?;
            let mut distinct = None;
            for &(_, arg) in incoming {
                let Some(mut value) = replace.get(arg.index()).copied() else {
                    return Err(DecompileError::Invalid("phi input".into()));
                };
                // A catch often restores an activation from a saved local.
                // Both paths still refer to the very same scope object.
                while replace[value.index()] != value
                    || matches!(location, Location::Scope(_)) && aliases[value.index()].is_some()
                {
                    budget.spend(1)?;
                    value = aliases[value.index()].unwrap_or(replace[value.index()]);
                    if value.index() >= n {
                        return Err(DecompileError::Invalid("bad scope alias".into()));
                    }
                }
                if value == *dest {
                    continue;
                }
                if distinct.is_some_and(|old| old != value) {
                    distinct = None;
                    break;
                }
                distinct = Some(value);
            }
            if let Some(value) = distinct {
                replace[dest.index()] = value;
                changed += 1;
            }
        }
        if changed == 0 {
            break;
        }
        removed += changed;
        for i in 0..n {
            let mut root = replace[i];
            while replace[root.index()] != root {
                budget.spend(1)?;
                root = replace[root.index()];
            }
            replace[i] = root;
        }
    }
    if removed > 0 {
        for block in &mut ir.cfg.blocks {
            block.instructions.retain_mut(|ins| {
                if let I::Phi { dest, .. } = ins
                    && replace[dest.index()] != *dest
                {
                    return false;
                }
                ins.map_uses(|v| replace.get(v.index()).copied().unwrap_or(v));
                true
            });
        }
    }
    Ok(removed)
}

pub fn infer_types(ir: &mut MethodIr, budget: &mut Budget) -> Result<()> {
    let n = ir.value_count();
    if n > budget.limits().values {
        return Err(DecompileError::Limit("values"));
    }
    let mut types: Vec<Option<Type>> = vec![None; n];
    let mut users = vec![vec![]; n];
    let mut work = VecDeque::new();
    for block in &ir.cfg.blocks {
        for (index, ins) in block.instructions.iter().enumerate() {
            if ins.dest().is_none() {
                continue;
            }
            let location = (block.id.0, index);
            work.push_back(location);
            let mut valid = true;
            ins.uses(|v| {
                if let Some(list) = users.get_mut(v.index()) {
                    list.push(location);
                } else {
                    valid = false;
                }
            });
            if !valid {
                return Err(DecompileError::Invalid("bad type input".into()));
            }
        }
    }
    while let Some((b, i)) = work.pop_front() {
        budget.spend(1)?;
        let ins = &ir.cfg.blocks[b].instructions[i];
        let Some(dest) = ins.dest() else { continue };
        let inferred = match ins {
            I::Phi { incoming, .. } => {
                budget.spend(incoming.len())?;
                incoming
                    .iter()
                    .filter_map(|(_, id)| types[id.index()].clone())
                    .reduce(|a: Type, b| a.join(&b))
            }
            I::Def {
                expr:
                    Expr {
                        op: O::Copy | O::Store(_),
                        args,
                    },
                ..
            } => args.first().and_then(|v| types[v.index()].clone()),
            I::Def {
                expr:
                    Expr {
                        op: O::Binary(op),
                        args,
                    },
                ..
            } if args.len() == 2 => types[args[0].index()]
                .as_ref()
                .zip(types[args[1].index()].as_ref())
                .map(|(a, b)| op.ty(a, b)),
            _ => ins.ty().cloned(),
        };
        if let Some(ty) = inferred
            && types[dest.index()].as_ref() != Some(&ty)
        {
            if let Type::Named(s) = &ty {
                budget.text(s.len())?;
            }
            types[dest.index()] = Some(ty);
            budget.spend(users[dest.index()].len())?;
            work.extend(users[dest.index()].iter().copied());
        }
    }
    for ins in ir.cfg.blocks.iter_mut().flat_map(|b| &mut b.instructions) {
        if let I::Def { dest, ty, .. } | I::Phi { dest, ty, .. } = ins
            && let Some(new_ty) = types[dest.index()].take()
        {
            *ty = new_ty;
        }
    }
    Ok(())
}
