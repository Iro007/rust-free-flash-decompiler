use crate::{
    BlockId as Id, Budget, DecompileError, Dominance, MethodIr, Region, Result, Type,
    emit::{Exit, Plan},
    expr::Atom,
};
use rffd_core::Vm;
use std::collections::{BTreeMap, HashMap, HashSet};

const DEPTH: usize = 32;

fn unsupported(reason: &str) -> DecompileError {
    DecompileError::Unsupported(reason.into())
}

fn loop_update(vm: Vm, lines: &[String]) -> Option<String> {
    fn assignment(line: &str) -> Option<(&str, &str)> {
        let (lhs, rhs) = line.strip_suffix(';')?.split_once(" = ")?;
        (crate::identifier(lhs) == lhs).then_some((lhs, rhs))
    }
    let (variable, value) = match lines {
        [line] => assignment(line)?,
        // AVM1 StoreRegister can leave the updated counter in a register
        // as well as the named variable. Preserve both writes on continue.
        [store, copy] if vm == Vm::Avm1 => {
            let (temp, value) = assignment(store)?;
            let (name, source) = assignment(copy)?;
            if temp != source {
                return None;
            }
            (name, value)
        }
        _ => return None,
    };
    for op in ['+', '-'] {
        if value == format!("{variable} {op} 1")
            || value == format!("int({variable} {op} 1)")
            || value == format!("Number({variable}) {op} 1")
        {
            return Some(
                lines
                    .iter()
                    .map(|s| s.trim_end_matches(';'))
                    .collect::<Vec<_>>()
                    .join(", "),
            );
        }
    }
    None
}

pub(crate) fn recover(
    ir: &MethodIr,
    dom: &Dominance,
    plan: &mut Plan,
    budget: &mut Budget,
) -> Result<String> {
    let post = ir.cfg.post_dominance(budget)?;
    let mut loops = HashMap::<Id, HashSet<Id>>::new();
    let pred = ir.cfg.predecessors()?;
    for &tail in &dom.order {
        for (head, _) in ir.cfg.blocks[tail.0].normal_edges() {
            if !dom.dominates(head, tail) {
                continue;
            }
            let members = loops.entry(head).or_default();
            members.insert(head);
            let mut work = vec![tail];
            while let Some(id) = work.pop() {
                if !members.insert(id) {
                    continue;
                }
                budget.spend(pred[id.0].len() + 1)?;
                work.extend(
                    pred[id.0]
                        .iter()
                        .copied()
                        .filter(|&p| dom.dominates(head, p)),
                );
            }
        }
    }
    let mut protected = BTreeMap::<usize, BTreeMap<usize, Vec<Region>>>::new();
    for r in &plan.regions {
        if dom.dominates(ir.cfg.entry, r.handler) {
            protected
                .entry(r.from)
                .or_default()
                .entry(r.to)
                .or_default()
                .push(r.clone());
        }
    }
    let consumed = crate::patterns::switches(ir, dom, &pred, plan, budget)?;
    let mut w = Writer {
        ir,
        post,
        plan,
        budget,
        loops,
        protected,
        visited: consumed.clone(),
        active_loop: None,
        out: String::new(),
    };
    let result = w.sequence(ir.cfg.entry, None, 0).and_then(|_| {
        if w.visited.len() == dom.order.len() && w.protected.values().all(BTreeMap::is_empty) {
            Ok(())
        } else {
            Err(unsupported("incomplete control-flow region"))
        }
    });
    if let Err(e) = result {
        if !matches!(e, DecompileError::Unsupported(_))
            || !w.plan.regions.is_empty()
            || !w.plan.enumeration.is_empty()
        {
            return Err(e);
        }
        w.plan
            .warnings
            .push(format!("Explicit block dispatch: {e}"));
        w.out.clear();
        w.dispatch(&dom.order, &consumed)?;
    }
    let mut text = String::new();
    let referenced = w
        .out
        .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '$'))
        .filter(|s| !s.is_empty() && w.plan.declarations.contains_key(*s))
        .collect::<HashSet<_>>();
    for (name, ty) in &w.plan.declarations {
        if !referenced.contains(name.as_str()) {
            continue;
        }
        let annotation = if w.plan.vm == Vm::Avm2 {
            format!(":{}", ty.name())
        } else {
            String::new()
        };
        let declaration = format!("var {name}{annotation};\n");
        w.budget.text(declaration.len())?;
        text.push_str(&declaration);
    }
    if w.out == "return;\n" || w.out.ends_with("\nreturn;\n") {
        w.out.truncate(w.out.len() - "return;\n".len());
    }
    text.push_str(&w.out);
    Ok(text)
}

struct Writer<'a> {
    ir: &'a MethodIr,
    post: Dominance,
    plan: &'a mut Plan,
    budget: &'a mut Budget,
    loops: HashMap<Id, HashSet<Id>>,
    protected: BTreeMap<usize, BTreeMap<usize, Vec<Region>>>,
    visited: HashSet<Id>,
    active_loop: Option<(Id, Id, bool)>,
    out: String,
}

impl Writer<'_> {
    fn line(&mut self, depth: usize, line: &str) -> Result<()> {
        for part in line.lines() {
            self.budget.text(depth * 4 + part.len() + 1)?;
            for _ in 0..depth {
                self.out.push_str("    ");
            }
            self.out.push_str(part);
            self.out.push('\n');
        }
        Ok(())
    }

    fn lines(&mut self, id: Id, depth: usize) -> Result<()> {
        for i in 0..self.plan.code[id.0].lines.len() {
            let line = self.plan.code[id.0].lines[i].clone();
            self.line(depth, &line)?;
        }
        Ok(())
    }

    fn moves(&mut self, from: Id, to: Id, depth: usize) -> Result<()> {
        let Some(moves) = self.plan.moves.get(&(from, to)).cloned() else {
            return Ok(());
        };
        self.budget.spend(moves.len())?;
        if let [(name, arg)] = &moves[..] {
            return self.line(depth, &format!("{name} = {};", arg.text));
        }
        // Phi assignments on the same edge read the old versions in parallel.
        for (i, (_, arg)) in moves.iter().enumerate() {
            self.plan
                .declarations
                .insert(format!("__rffd_copy{i}"), Type::Any);
            self.line(depth, &format!("__rffd_copy{i} = {};", arg.text))?;
        }
        for (i, (name, _)) in moves.iter().enumerate() {
            self.line(depth, &format!("{name} = __rffd_copy{i};"))?;
        }
        Ok(())
    }

    fn loop_control(&self, to: Id) -> Option<(String, Id)> {
        let (latch, exit, labeled) = self.active_loop?;
        let control = |dest| {
            if dest == latch {
                Some(("continue;".into(), latch))
            } else if dest == exit {
                let statement = if labeled {
                    format!("break __rffd_loop{};", latch.0)
                } else {
                    "break;".into()
                };
                Some((statement, exit))
            } else {
                None
            }
        };
        if let Some(direct) = control(to) {
            return Some(direct);
        }
        let code = &self.plan.code[to.0];
        if code.lines.is_empty()
            && let Exit::Jump(dest) = code.exit
        {
            return control(dest);
        }
        None
    }

    fn edge(&mut self, from: Id, to: Id, stop: Option<Id>, depth: usize) -> Result<bool> {
        self.moves(from, to, depth)?;
        self.sequence(to, stop, depth)
    }

    // True means the path reaches `stop`, false means it terminates.
    fn sequence(&mut self, mut id: Id, stop: Option<Id>, depth: usize) -> Result<bool> {
        if depth > DEPTH {
            return Err(unsupported("nested control flow"));
        }
        while Some(id) != stop {
            self.budget.spend(1)?;
            if let Some((keyword, dest)) = self.loop_control(id)
                && dest == id
            {
                self.line(depth, &keyword)?;
                return Ok(false);
            }
            let offset = self.ir.cfg.blocks[id.0].start_offset;
            if let Some((to, handlers)) =
                self.protected.get_mut(&offset).and_then(BTreeMap::pop_last)
            {
                let Some(next) = self.try_catch(id, to, &handlers, depth)? else {
                    return Ok(false);
                };
                id = next;
                continue;
            }
            if !self.visited.insert(id) {
                return Err(unsupported("shared or irreducible branch"));
            }
            if self.loops.contains_key(&id) {
                let Some(next) = self.natural_loop(id, depth)? else {
                    return Ok(false);
                };
                id = next;
                continue;
            }
            self.lines(id, depth)?;
            match self.plan.code[id.0].exit.clone() {
                Exit::End => return Ok(false),
                Exit::Jump(to) => {
                    self.moves(id, to, depth)?;
                    id = to;
                }
                Exit::Return(value) => {
                    self.line(
                        depth,
                        &value.map_or_else(|| "return;".into(), |s| format!("return {s};")),
                    )?;
                    return Ok(false);
                }
                Exit::Throw(s) => {
                    self.line(depth, &format!("throw {s};"))?;
                    return Ok(false);
                }
                Exit::Branch { test, yes, no } => {
                    let control = self
                        .loop_control(yes)
                        .map(|edge| (yes, no, test.text.clone(), edge))
                        .or_else(|| {
                            self.loop_control(no)
                                .map(|edge| (no, yes, test.negate(), edge))
                        });
                    if let Some((first, other, condition, (keyword, dest))) = control {
                        self.line(depth, &format!("if ({condition}) {{"))?;
                        self.moves(id, first, depth + 1)?;
                        if first != dest {
                            self.visited.insert(first);
                            self.moves(first, dest, depth + 1)?;
                        }
                        self.line(depth + 1, &keyword)?;
                        self.line(depth, "}")?;
                        self.moves(id, other, depth)?;
                        id = other;
                        continue;
                    }
                    let join = self.post.immediate[id.0]
                        .filter(|&j| !self.visited.contains(&j) || Some(j) == stop)
                        .filter(|&j| self.active_loop.is_none_or(|(_, exit, _)| j != exit));
                    if let Some(next) = join
                        && self.conditional(id, next, depth)?
                    {
                        id = next;
                        continue;
                    }
                    let guard = |to: Id| {
                        matches!(self.plan.code[to.0].exit, Exit::Return(_) | Exit::Throw(_))
                            && Some(to) != stop
                            && Some(to) != join
                    };
                    let invert = Some(yes) == join
                        || guard(no) && !guard(yes)
                        || join.is_none() && no < yes && !guard(yes);
                    let (first, second, condition) = if invert {
                        (no, yes, test.negate())
                    } else {
                        (yes, no, test.text)
                    };
                    let early = guard(first);
                    self.line(depth, &format!("if ({condition}) {{"))?;
                    self.edge(id, first, join.or(stop), depth + 1)?;
                    if early {
                        self.line(depth, "}")?;
                        self.moves(id, second, depth)?;
                        id = second;
                        continue;
                    }
                    if Some(second) != join || self.plan.moves.contains_key(&(id, second)) {
                        self.line(depth, "} else {")?;
                        self.edge(id, second, join.or(stop), depth + 1)?;
                    }
                    self.line(depth, "}")?;
                    let Some(next) = join else { return Ok(false) };
                    id = next;
                }
                Exit::Switch { test, arms } => {
                    let join = self.post.immediate[id.0]
                        .filter(|&j| !self.visited.contains(&j) || Some(j) == stop)
                        .filter(|&j| self.active_loop.is_none_or(|(_, exit, _)| j != exit));
                    self.line(depth, &format!("switch ({}) {{", test.text))?;
                    let mut groups = BTreeMap::<Id, Vec<Option<String>>>::new();
                    for (label, target) in arms {
                        groups.entry(target).or_default().push(label);
                    }
                    let mut groups = groups.into_iter().peekable();
                    while let Some((target, labels)) = groups.next() {
                        for label in labels {
                            self.line(
                                depth + 1,
                                &label.map_or_else(|| "default:".into(), |v| format!("case {v}:")),
                            )?;
                        }
                        let end = join.or(stop);
                        // Fall through only when all paths enter the adjacent arm
                        // and that arm has no dispatch-only phi assignments.
                        let next = groups.peek().map(|&(to, _)| to).filter(|&to| {
                            Some(target) != end
                                && Some(to) != end
                                && self.post.dominates(to, target)
                                && !self.plan.moves.contains_key(&(id, to))
                        });
                        if self.edge(id, target, next.or(end), depth + 2)? && next.is_none() {
                            self.line(depth + 2, "break;")?;
                        }
                    }
                    self.line(depth, "}")?;
                    let Some(next) = join else { return Ok(false) };
                    id = next;
                }
            }
        }
        Ok(true)
    }

    fn conditional(&mut self, id: Id, join: Id, depth: usize) -> Result<bool> {
        if !self.plan.regions.is_empty() {
            return Ok(false);
        }
        let mut visited = HashSet::new();
        let Some((name, value)) = self.expression_tree(id, join, &mut visited, 0)? else {
            return Ok(false);
        };
        self.visited.extend(visited);
        self.line(depth, &format!("{name} = {};", value.text))?;
        Ok(true)
    }

    fn expression_tree(
        &mut self,
        id: Id,
        join: Id,
        seen: &mut HashSet<Id>,
        depth: usize,
    ) -> Result<Option<(String, Atom)>> {
        self.budget.spend(1)?;
        if depth > DEPTH
            || depth > 0
                && (!self.plan.code[id.0].lines.is_empty()
                    || self.visited.contains(&id)
                    || !seen.insert(id))
        {
            return Ok(None);
        }
        let exit = self.plan.code[id.0].exit.clone();
        let mut expression = |to: Id| -> Result<Option<(String, Atom)>> {
            if let Some(moves) = self.plan.moves.get(&(id, to)) {
                if let [item] = moves.as_slice()
                    && to == join
                {
                    return Ok(Some(item.clone()));
                }
                return Ok(None);
            }
            if to == join {
                return Ok(None);
            }
            self.expression_tree(to, join, seen, depth + 1)
        };
        match exit {
            Exit::Jump(to) => expression(to),
            Exit::Branch { test, yes, no } => {
                let Some((name, left)) = expression(yes)? else {
                    return Ok(None);
                };
                let Some((other, right)) = expression(no)? else {
                    return Ok(None);
                };
                if name != other {
                    return Ok(None);
                }
                self.budget
                    .text(test.text.len() + left.text.len() + right.text.len())?;
                Ok(Some((name, test.conditional(&left, &right))))
            }
            _ => Ok(None),
        }
    }

    fn natural_loop(&mut self, id: Id, depth: usize) -> Result<Option<Id>> {
        match self.plan.code[id.0].exit.clone() {
            Exit::Branch { test, yes, no } => {
                let members = &self.loops[&id];
                let (body, after, test) = match (members.contains(&yes), members.contains(&no)) {
                    (true, false) => (yes, no, test.text),
                    (false, true) => (no, yes, test.negate()),
                    _ => return Err(unsupported("loop with multiple latches")),
                };
                let simple = self.plan.code[id.0].lines.is_empty();
                let empty_back_edge = self.plan.code[body.0].lines.is_empty()
                    && matches!(self.plan.code[body.0].exit, Exit::Jump(to) if to == id)
                    && !self.plan.moves.contains_key(&(body, id));
                if !simple
                    && (body == id || empty_back_edge)
                    && !self.plan.moves.contains_key(&(id, body))
                {
                    self.visited.insert(body);
                    self.line(depth, "do {")?;
                    self.lines(id, depth + 1)?;
                    self.line(depth, &format!("}} while ({test});"))?;
                } else {
                    let mut latch = id;
                    let mut update = None;
                    if simple && !self.plan.enumeration.contains_key(&id) {
                        let mut tails = members.iter().copied().filter(
                            |&b| matches!(self.plan.code[b.0].exit, Exit::Jump(to) if to == id),
                        );
                        if let Some(tail) = tails.next()
                            && tails.next().is_none()
                            && tail != body
                            && !self.plan.moves.contains_key(&(tail, id))
                            && let Some(expr) =
                                loop_update(self.plan.vm, &self.plan.code[tail.0].lines)
                        {
                            update = Some(expr);
                            latch = tail;
                            self.visited.insert(latch);
                        }
                    }
                    // Post-dominance omits nonterminating exits. Make the
                    // target of a loop break explicit even inside switch arms.
                    self.budget.spend(self.plan.code.len())?;
                    let labeled = self
                        .plan
                        .code
                        .iter()
                        .any(|b| matches!(b.exit, Exit::Switch { .. }));
                    if labeled {
                        self.line(depth, &format!("__rffd_loop{}:", latch.0))?;
                    }
                    if let Some(enumeration) = self.plan.enumeration.get(&id) {
                        if !simple || body != yes {
                            return Err(unsupported("noncanonical enumeration"));
                        }
                        self.line(depth, &format!("{enumeration} {{"))?;
                    } else if let Some(update) = update {
                        self.line(depth, &format!("for (; {test}; {update}) {{"))?;
                    } else if simple {
                        self.line(depth, &format!("while ({test}) {{"))?;
                    } else {
                        self.line(depth, "while (true) {")?;
                        self.lines(id, depth + 1)?;
                        self.line(depth + 1, &format!("if (!({test})) break;"))?;
                    }
                    let outer = self.active_loop.replace((latch, after, labeled));
                    self.edge(id, body, Some(latch), depth + 1)?;
                    self.active_loop = outer;
                    self.line(depth, "}")?;
                }
                self.moves(id, after, depth)?;
                Ok(Some(after))
            }
            Exit::Jump(target) => {
                self.line(depth, "while (true) {")?;
                self.lines(id, depth + 1)?;
                self.edge(id, target, Some(id), depth + 1)?;
                self.line(depth, "}")?;
                self.unreachable_tail(depth)?;
                Ok(None)
            }
            _ => Err(unsupported("loop headed by a switch")),
        }
    }

    fn try_catch(
        &mut self,
        start: Id,
        end: usize,
        handlers: &[Region],
        depth: usize,
    ) -> Result<Option<Id>> {
        if let [region] = handlers
            && let Some(cleanup) =
                crate::patterns::Cleanup::recognize(self.ir, region, self.budget)?
        {
            cleanup.apply(self.plan);
            self.visited.extend(cleanup.consumed);
            let catches = self
                .protected
                .get_mut(&region.from)
                .and_then(BTreeMap::pop_last)
                .map(|(_, regions)| regions)
                .unwrap_or_default();
            self.line(depth, "try {")?;
            self.sequence(start, Some(cleanup.dispatch), depth + 1)?;
            for r in catches {
                self.line(depth, &format!("}} catch ({}:{}) {{", r.name, r.ty.name()))?;
                self.sequence(r.handler, Some(cleanup.dispatch), depth + 1)?;
            }
            self.line(depth, "} finally {")?;
            self.lines(cleanup.dispatch, depth + 1)?;
            self.line(depth, "}")?;
            self.moves(cleanup.dispatch, cleanup.after, depth)?;
            return Ok(Some(cleanup.after));
        }
        let blocks = &self.ir.cfg.blocks;
        let from = blocks[start.0].start_offset;
        let mut continuation = None;
        for block in blocks[start.0..]
            .iter()
            .take_while(|b| b.start_offset < end)
        {
            self.budget.spend(1 + block.successors.len())?;
            for (to, _) in block.normal_edges() {
                if !(from..end).contains(&blocks[to.0].start_offset)
                    && continuation.replace(to).is_some_and(|other| other != to)
                {
                    return Err(unsupported("multiple exits from try"));
                }
            }
        }
        let mut join = continuation;
        for r in handlers {
            let mut candidate = join;
            while let Some(at) = candidate {
                self.budget.spend(1)?;
                if self.post.dominates(at, r.handler) {
                    join = Some(at);
                    break;
                }
                // A handler that returns or throws independently does not
                // constrain the normal continuation of the protected range.
                candidate = self.post.immediate[at.0];
            }
        }
        if continuation != join
            && let Some(id) = continuation
            && (!self.plan.code[id.0].lines.is_empty()
                || !matches!(self.plan.code[id.0].exit, Exit::Jump(to) if Some(to) == join))
        {
            return Err(unsupported("nontrivial unprotected continuation"));
        }
        self.line(depth, "try {")?;
        self.sequence(start, join, depth + 1)?;
        for r in handlers {
            self.line(depth, &format!("}} catch ({}:{}) {{", r.name, r.ty.name()))?;
            self.sequence(r.handler, join, depth + 1)?;
        }
        self.line(depth, "}")?;
        if join.is_none() && self.plan.vm == Vm::Avm2 {
            // Strict ASC still expects a terminal after all-returning handlers.
            self.line(depth, "throw new Error(\"Unreachable try exit\");")?;
        }
        Ok(join)
    }

    fn dispatch_edge(&mut self, from: Id, to: Id, depth: usize) -> Result<()> {
        self.moves(from, to, depth)?;
        self.line(depth, &format!("__rffd_pc = {};", to.0))?;
        self.line(depth, "continue;")
    }

    // Strict AS3 compilers require a terminal even after an infinite loop.
    fn unreachable_tail(&mut self, depth: usize) -> Result<()> {
        if self.plan.vm == Vm::Avm2 {
            self.line(depth, "throw new Error(\"Unreachable loop exit\");")?;
        }
        Ok(())
    }

    fn dispatch(&mut self, order: &[Id], consumed: &HashSet<Id>) -> Result<()> {
        self.plan.declarations.insert("__rffd_pc".into(), Type::Int);
        self.line(0, &format!("__rffd_pc = {};", self.ir.cfg.entry.0))?;
        self.line(0, "while (__rffd_pc >= 0) {")?;
        self.line(1, "switch (__rffd_pc) {")?;
        let mut falls_through = false;
        for &id in order.iter().filter(|id| !consumed.contains(id)) {
            self.budget.spend(1)?;
            self.line(2, &format!("case {}:", id.0))?;
            self.lines(id, 3)?;
            match self.plan.code[id.0].exit.clone() {
                Exit::End => {
                    falls_through = true;
                    self.line(3, "__rffd_pc = -1;\nbreak;")?;
                }
                Exit::Return(value) => self.line(
                    3,
                    &value.map_or_else(|| "return;".into(), |s| format!("return {s};")),
                )?,
                Exit::Throw(s) => self.line(3, &format!("throw {s};"))?,
                Exit::Jump(to) => self.dispatch_edge(id, to, 3)?,
                Exit::Branch { test, yes, no } => {
                    self.line(3, &format!("if ({}) {{", test.text))?;
                    self.dispatch_edge(id, yes, 4)?;
                    self.line(3, "}")?;
                    self.dispatch_edge(id, no, 3)?;
                }
                Exit::Switch { test, arms } => {
                    self.line(3, &format!("switch ({}) {{", test.text))?;
                    let mut emitted = HashSet::new();
                    for (label, to) in arms {
                        self.line(
                            4,
                            &label.map_or_else(|| "default:".into(), |s| format!("case {s}:")),
                        )?;
                        if self.plan.moves.contains_key(&(id, to)) && !emitted.insert(to) {
                            return Err(unsupported("repeated switch edge with parallel copies"));
                        }
                        self.dispatch_edge(id, to, 5)?;
                    }
                    self.line(3, "}")?;
                }
            }
        }
        self.line(1, "}")?;
        self.line(0, "}")?;
        if !falls_through {
            self.unreachable_tail(0)?;
        }
        Ok(())
    }
}
