use crate::{
    BasicBlock, BlockId, Budget, ControlFlowGraph, DecompileError, EdgeKind, IrInstruction, Result,
};
use rffd_core::{
    MethodDisasm,
    abc::Exception,
    avm1::ActionBlock,
    opcode::{Code, Op},
};
use std::{collections::BTreeMap, ops::Range};
use swf::avm1::types::Action;

pub trait CfgBuilder: Send + Sync {
    fn build_cfg(&self, disasm: &MethodDisasm) -> Result<ControlFlowGraph>;
}

#[derive(Debug, Default)]
pub struct LinearCfgBuilder;

#[derive(Debug)]
enum Flow {
    Next,
    RegisterWrite,
    Stop,
    Jump(usize),
    Test { target: usize, on_true: bool },
    Switch { default: usize, cases: Vec<usize> },
}

fn may_throw(op: &Op) -> bool {
    use Code::*;
    !matches!(
        op.code,
        Nop | Label
            | Debug
            | DebugFile
            | DebugLine
            | Bkpt
            | BkptLine
            | Timestamp
            | PushNull
            | PushUndefined
            | PushTrue
            | PushFalse
            | PushByte
            | PushShort
            | PushNaN
            | PushInt
            | PushUint
            | PushDouble
            | PushString
            | Pop
            | Swap
            | Dup
            | PopScope
            | GetLocal
            | GetLocal0
            | GetLocal1
            | GetLocal2
            | GetLocal3
            | Kill
            | SetLocal
            | SetLocal0
            | SetLocal1
            | SetLocal2
            | SetLocal3
            | Jump
            | IfFalse
            | IfTrue
            | IfStrictEq
            | IfStrictNe
            | ReturnVoid
            | StrictEquals
            | Not
            | ConvertB
            | CoerceB
            | CoerceA
            | TypeOf
    )
}

fn invalid(message: impl Into<String>) -> DecompileError {
    DecompileError::CfgError(message.into())
}

fn address(base: usize, delta: i32) -> Result<usize> {
    base.checked_add_signed(delta as isize)
        .ok_or_else(|| invalid("negative target"))
}

pub(crate) struct Layout {
    pub cfg: ControlFlowGraph,
    pub ranges: Vec<Range<usize>>,
    pub handler_entries: BTreeMap<usize, BlockId>,
}

impl Layout {
    pub fn avm2(
        ops: &[Op],
        end: usize,
        exceptions: &[Exception],
        budget: &mut Budget,
    ) -> Result<Self> {
        let mut flows = Vec::with_capacity(ops.len());
        let mut protected = exceptions
            .iter()
            .map(|e| (e.from, e.to))
            .collect::<Vec<_>>();
        protected.sort_unstable();
        let mut regions = protected.into_iter().peekable();
        let mut protected_until = 0;
        for op in ops {
            while let Some((_, end)) = regions.next_if(|&(from, _)| from <= op.offset) {
                protected_until = protected_until.max(end);
            }
            let target = || op.target().ok_or_else(|| invalid("invalid AVM2 jump"));
            let flow = match op.code {
                Code::SetLocal
                | Code::SetLocal0
                | Code::SetLocal1
                | Code::SetLocal2
                | Code::SetLocal3
                | Code::Kill
                | Code::IncLocal
                | Code::IncLocalI
                | Code::DecLocal
                | Code::DecLocalI
                | Code::HasNext2
                    if op.offset < protected_until =>
                {
                    Flow::RegisterWrite
                }
                Code::ReturnValue | Code::ReturnVoid | Code::Throw => Flow::Stop,
                Code::Jump => Flow::Jump(target()?),
                Code::LookupSwitch => {
                    budget.spend(op.cases.len())?;
                    Flow::Switch {
                        default: target()?,
                        cases: op
                            .cases
                            .iter()
                            .map(|&d| address(op.offset, d))
                            .collect::<Result<_>>()?,
                    }
                }
                code if op.is_branch() => Flow::Test {
                    target: target()?,
                    on_true: code != Code::IfFalse,
                },
                _ => Flow::Next,
            };
            flows.push((op.offset, flow));
        }
        let mut layout = Self::build(&flows, end, exceptions, budget)?;
        for (block, range) in layout.cfg.blocks.iter_mut().zip(&layout.ranges) {
            if !ops[range.clone()].iter().any(may_throw) {
                block
                    .successors
                    .retain(|(_, k)| *k != EdgeKind::ExceptionHandler);
            }
        }
        if !exceptions.is_empty() {
            layout.split_shared_handlers(exceptions, budget)?;
        }
        Ok(layout)
    }

    // Only the exceptional path resets the stack and pushes the caught value.
    // Let a shared target merge this path with regular jumps like any other join.
    fn split_shared_handlers(
        &mut self,
        exceptions: &[Exception],
        budget: &mut Budget,
    ) -> Result<()> {
        let mut normal = vec![false; self.cfg.blocks.len()];
        normal[self.cfg.entry.0] = true;
        for block in &self.cfg.blocks {
            for (to, _) in block.normal_edges() {
                normal[to.0] = true;
            }
        }
        let mut split = BTreeMap::new();
        for exc in exceptions {
            let target = self.handler_entries[&exc.target];
            if !normal.get(target.0).copied().unwrap_or_default() {
                continue;
            }
            if self.cfg.blocks.len() >= budget.limits().blocks {
                return Err(DecompileError::Limit("exception entries"));
            }
            let id = BlockId(self.cfg.blocks.len());
            self.cfg.blocks.push(BasicBlock {
                id,
                start_offset: exc.target,
                instructions: vec![],
                successors: vec![(target, EdgeKind::Fallthrough)],
            });
            self.ranges.push(0..0);
            self.handler_entries.insert(exc.target, id);
            split.insert(target, id);
        }
        for block in &mut self.cfg.blocks {
            for (target, kind) in &mut block.successors {
                if *kind == EdgeKind::ExceptionHandler
                    && let Some(&entry) = split.get(target)
                {
                    *target = entry;
                }
            }
        }
        Ok(())
    }

    pub fn avm1(block: &ActionBlock<'_>, budget: &mut Budget) -> Result<Self> {
        let mut flows = Vec::with_capacity(block.ops.len());
        let end = block.ops.last().map_or(0, |op| op.end);
        for (i, op) in block.ops.iter().enumerate() {
            let skip = |count: u8| Flow::Test {
                target: block
                    .ops
                    .get(i + 1 + usize::from(count))
                    .map_or(end, |op| op.offset),
                on_true: false,
            };
            let flow = match &op.action {
                Action::End | Action::Return | Action::Throw => Flow::Stop,
                Action::If(a) => Flow::Test {
                    target: address(op.end, i32::from(a.offset))?,
                    on_true: true,
                },
                Action::Jump(j) => Flow::Jump(address(op.end, i32::from(j.offset))?),
                Action::WaitForFrame(a) => skip(a.num_actions_to_skip),
                Action::WaitForFrame2(a) => skip(a.num_actions_to_skip),
                _ => Flow::Next,
            };
            flows.push((op.offset, flow));
        }
        Self::build(&flows, end, &[], budget)
    }

    fn build(
        flows: &[(usize, Flow)],
        end: usize,
        exceptions: &[Exception],
        budget: &mut Budget,
    ) -> Result<Self> {
        if budget.limits().blocks == 0 {
            return Err(DecompileError::Limit("block count"));
        }
        if flows.len() > budget.limits().instructions {
            return Err(DecompileError::Limit("instruction count"));
        }
        budget.spend(flows.len())?;
        if flows.windows(2).any(|pair| pair[0].0 >= pair[1].0)
            || flows.last().is_some_and(|(offset, _)| *offset >= end)
        {
            return Err(invalid("invalid instruction offsets"));
        }
        let start = flows.first().map_or(0, |(offset, _)| *offset);
        let mut leaders = BTreeMap::from([(start, 0)]);
        let mut back_to_entry = false;
        let mut target = |at: usize| -> Result<()> {
            let index = if at == end {
                flows.len()
            } else {
                flows
                    .binary_search_by_key(&at, |(pos, _)| *pos)
                    .map_err(|_| invalid(format!("0x{at:x} is not an instruction boundary")))?
            };
            if at == start {
                back_to_entry = true;
            }
            leaders.insert(at, index);
            if leaders.len() > budget.limits().blocks {
                return Err(DecompileError::Limit("block count"));
            }
            Ok(())
        };
        for (i, (_, flow)) in flows.iter().enumerate() {
            match flow {
                Flow::Next => continue,
                Flow::Jump(at) | Flow::Test { target: at, .. } => target(*at)?,
                Flow::Switch { default, cases } => {
                    target(*default)?;
                    for &case in cases {
                        target(case)?;
                    }
                }
                Flow::Stop | Flow::RegisterWrite => {}
            }
            if let Some((at, _)) = flows.get(i + 1) {
                target(*at)?;
            } else if matches!(flow, Flow::Test { .. }) {
                target(end)?;
            }
        }
        for e in exceptions {
            if e.from >= e.to || e.to > end || e.target >= end {
                return Err(invalid("invalid exception range"));
            }
            if e.from != start {
                target(e.from)?;
            }
            if e.to < end {
                target(e.to)?;
            }
            target(e.target)?;
        }
        if back_to_entry && leaders.len() == budget.limits().blocks {
            return Err(DecompileError::Limit("entry block"));
        }
        let mut blocks = Vec::with_capacity(leaders.len() + 1);
        let mut offsets = BTreeMap::new();
        let mut ranges = Vec::with_capacity(leaders.len() + 1);
        // A synthetic predecessor supplies the initial values for an entry loop.
        if back_to_entry {
            blocks.push(BasicBlock {
                id: BlockId(0),
                start_offset: start,
                instructions: vec![],
                successors: vec![(BlockId(1), EdgeKind::Fallthrough)],
            });
            ranges.push(0..0);
        }
        let mut leaders = leaders.into_iter().peekable();
        while let Some((at, index)) = leaders.next() {
            let id = BlockId(blocks.len());
            offsets.insert(at, id);
            let until = leaders.peek().map_or(flows.len(), |&(_, idx)| idx);
            ranges.push(index..until);
            blocks.push(BasicBlock {
                id,
                start_offset: at,
                instructions: vec![],
                successors: vec![],
            });
        }
        let count = blocks.len();
        for (block, range) in blocks.iter_mut().zip(&ranges) {
            if range.is_empty() {
                continue;
            }
            let next = BlockId(block.id.0 + 1);
            let edges = &mut block.successors;
            match &flows[range.end - 1].1 {
                Flow::Next | Flow::RegisterWrite if next.0 < count => {
                    edges.push((next, EdgeKind::Fallthrough))
                }
                Flow::Next | Flow::RegisterWrite | Flow::Stop => {}
                Flow::Jump(at) => edges.push((offsets[at], EdgeKind::UnconditionalJump)),
                Flow::Test { target, on_true } => {
                    let branch = offsets[target];
                    if branch == next {
                        edges.push((next, EdgeKind::Fallthrough));
                    } else {
                        let (yes, no) = if *on_true {
                            (branch, next)
                        } else {
                            (next, branch)
                        };
                        edges.push((yes, EdgeKind::TrueBranch));
                        edges.push((no, EdgeKind::FalseBranch));
                    }
                }
                Flow::Switch { default, cases } => {
                    edges.push((offsets[default], EdgeKind::SwitchDefault));
                    for (i, at) in cases.iter().enumerate() {
                        edges.push((offsets[at], EdgeKind::SwitchCase(i as i32)));
                    }
                }
            }
        }
        for e in exceptions {
            let handler = offsets[&e.target];
            for (_, id) in offsets.range(e.from..e.to) {
                let edges = &mut blocks[id.0].successors;
                budget.spend(edges.len() + 1)?;
                let edge = (handler, EdgeKind::ExceptionHandler);
                if !edges.contains(&edge) {
                    edges.push(edge);
                }
            }
        }
        Ok(Self {
            cfg: ControlFlowGraph {
                entry: BlockId(0),
                blocks,
            },
            ranges,
            handler_entries: offsets,
        })
    }
}

impl CfgBuilder for LinearCfgBuilder {
    fn build_cfg(&self, disasm: &MethodDisasm) -> Result<ControlFlowGraph> {
        if let Some(reason) = &disasm.error {
            return Err(DecompileError::FaultedBytecode {
                method_index: disasm.method_index,
                reason: reason.clone(),
            });
        }
        let mut budget = Budget::default();
        let mut flows = Vec::new();
        let mut end = 0;
        for i in &disasm.instructions {
            let name = i.mnemonic.as_str();
            let mut targets = i.operands.split("-> ").skip(1).map(|s| {
                let hex = s
                    .strip_prefix("0x")
                    .ok_or_else(|| invalid("invalid target"))?;
                let n = hex.bytes().take_while(u8::is_ascii_hexdigit).count();
                usize::from_str_radix(&hex[..n], 16).map_err(|_| invalid("invalid address"))
            });
            let missing = || invalid(format!("missing branch target at 0x{:x}", i.offset));
            let len = if matches!(name, "Jump" | "If") {
                5
            } else if name.starts_with("if") || name == "jump" {
                4
            } else {
                1
            };
            end = i
                .offset
                .checked_add(len)
                .ok_or_else(|| invalid("address overflow"))?;
            let flow = match name {
                "returnvoid" | "returnvalue" | "throw" | "Return" | "End" | "Throw" => Flow::Stop,
                "jump" | "Jump" => Flow::Jump(targets.next().ok_or_else(missing)??),
                "lookupswitch" => Flow::Switch {
                    default: targets.next().ok_or_else(missing)??,
                    cases: targets.collect::<Result<_>>()?,
                },
                _ if name.starts_with("if") || name == "If" => Flow::Test {
                    target: targets.next().ok_or_else(missing)??,
                    on_true: name != "iffalse",
                },
                _ => Flow::Next,
            };
            flows.push((i.offset, flow));
        }
        let mut layout = Layout::build(&flows, end, &[], &mut budget)?;
        for (block, range) in layout.cfg.blocks.iter_mut().zip(layout.ranges) {
            for i in &disasm.instructions[range] {
                block.instructions.push(IrInstruction::RawOp {
                    offset: i.offset,
                    opcode: i.opcode,
                    mnemonic: i.mnemonic.clone(),
                    operands: i.operands.clone(),
                });
            }
        }
        Ok(layout.cfg)
    }
}

impl ControlFlowGraph {
    pub fn predecessors(&self) -> Result<Vec<Vec<BlockId>>> {
        if self.entry.0 >= self.blocks.len() {
            return Err(invalid("missing entry"));
        }
        let mut pred = vec![Vec::new(); self.blocks.len()];
        for (index, block) in self.blocks.iter().enumerate() {
            if block.id.0 != index {
                return Err(invalid("block index mismatch"));
            }
            for &(target, _) in &block.successors {
                let incoming = pred
                    .get_mut(target.0)
                    .ok_or_else(|| invalid("edge outside CFG"))?;
                if incoming.last() != Some(&block.id) {
                    incoming.push(block.id);
                }
            }
        }
        Ok(pred)
    }

    pub fn dominance(&self, budget: &mut Budget) -> Result<Dominance> {
        let predecessors = self.predecessors()?;
        let edges = self
            .blocks
            .iter()
            .map(|b| b.successors.iter().map(|&(id, _)| id).collect())
            .collect::<Vec<_>>();
        Dominance::compute(self.entry, &edges, &predecessors, budget)
    }

    /// Post-dominance of normal edges. An implicit common exit allows multiple returns.
    pub fn post_dominance(&self, budget: &mut Budget) -> Result<Dominance> {
        self.predecessors()?;
        let n = self.blocks.len();
        let mut succ = vec![vec![]; n + 1];
        let mut pred = vec![vec![]; n + 1];
        for b in &self.blocks {
            let edges = &mut succ[b.id.0];
            edges.extend(b.normal_edges().map(|(id, _)| id));
            if edges.is_empty() {
                edges.push(BlockId(n));
            }
            for dst in edges {
                pred[dst.0].push(b.id);
            }
        }
        let mut result = Dominance::compute(BlockId(n), &pred, &succ, budget)?;
        result.immediate.pop();
        result.frontier.pop();
        result.order.retain(|id| id.0 != n);
        for parent in &mut result.immediate {
            if *parent == Some(BlockId(n)) {
                *parent = None;
            }
        }
        Ok(result)
    }
}

#[derive(Debug)]
pub struct Dominance {
    pub order: Vec<BlockId>,
    pub immediate: Vec<Option<BlockId>>,
    pub frontier: Vec<Vec<BlockId>>,
    intervals: Vec<(usize, usize)>,
}

impl Dominance {
    pub fn dominates(&self, parent: BlockId, node: BlockId) -> bool {
        let Some(&(start, end)) = self.intervals.get(parent.0) else {
            return false;
        };
        self.intervals
            .get(node.0)
            .is_some_and(|&(lo, hi)| hi != 0 && start <= lo && hi <= end)
    }

    fn compute(
        root: BlockId,
        edges: &[Vec<BlockId>],
        pred: &[Vec<BlockId>],
        budget: &mut Budget,
    ) -> Result<Self> {
        let n = edges.len();
        let mut seen = vec![false; n];
        let mut order = Vec::new();
        let mut stack = vec![(root, 0)];
        seen[root.0] = true;
        while let Some((node, i)) = stack.last_mut() {
            if let Some(&next) = edges[node.0].get(*i) {
                *i += 1;
                if !std::mem::replace(&mut seen[next.0], true) {
                    stack.push((next, 0));
                }
            } else {
                order.push(*node);
                stack.pop();
            }
        }
        order.reverse();
        let mut rank = vec![0; n];
        for (i, id) in order.iter().enumerate() {
            rank[id.0] = i;
        }
        let mut immediate = vec![None; n];
        immediate[root.0] = Some(root);
        loop {
            let mut changed = false;
            for &node in &order[1..] {
                budget.spend(pred[node.0].len() + 1)?;
                let mut known = pred[node.0]
                    .iter()
                    .copied()
                    .filter(|p| immediate[p.0].is_some());
                let Some(mut ancestor) = known.next() else {
                    continue;
                };
                for mut p in known {
                    while p != ancestor {
                        budget.spend(1)?;
                        let walk = if rank[p.0] > rank[ancestor.0] {
                            &mut p
                        } else {
                            &mut ancestor
                        };
                        *walk = immediate[walk.0].ok_or_else(|| invalid("missing dominator"))?;
                    }
                }
                if immediate[node.0] != Some(ancestor) {
                    immediate[node.0] = Some(ancestor);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        let mut frontier = vec![Vec::new(); n];
        let mut children = vec![Vec::new(); n];
        for &node in &order[1..] {
            let Some(idom) = immediate[node.0] else {
                continue;
            };
            children[idom.0].push(node);
            if pred[node.0].len() < 2 {
                continue;
            }
            for &p in &pred[node.0] {
                if !seen[p.0] {
                    continue;
                }
                let mut runner = p;
                while runner != idom {
                    budget.spend(1)?;
                    if frontier[runner.0].last() == Some(&node) {
                        break;
                    }
                    frontier[runner.0].push(node);
                    runner =
                        immediate[runner.0].ok_or_else(|| invalid("broken dominator chain"))?;
                }
            }
        }
        immediate[root.0] = None;
        let mut intervals = vec![(0, 0); n];
        let mut time = 1;
        let mut todo = vec![(root, false)];
        while let Some((node, finished)) = todo.pop() {
            if finished {
                intervals[node.0].1 = time;
            } else {
                intervals[node.0].0 = time;
                todo.push((node, true));
                todo.extend(children[node.0].iter().map(|&child| (child, false)));
            }
            time += 1;
        }
        Ok(Self {
            order,
            immediate,
            frontier,
            intervals,
        })
    }
}
