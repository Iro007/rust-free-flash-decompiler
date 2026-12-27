use crate::{
    BlockId, Budget, DecompileError, DecompileResult, Decompiler, EdgeKind as Edge, Expr,
    IrInstruction as I, Location, MethodIr, Operation as O, Property, Region, Result, SsaValue,
    Type,
    expr::{Atom, Bindings, Kind},
    structure,
};
use rffd_core::Vm;
use std::collections::{BTreeMap, HashMap, HashSet};

pub struct ActionScript {
    pub vm: Vm,
}

impl Default for ActionScript {
    fn default() -> Self {
        Self { vm: Vm::Avm2 }
    }
}

impl Decompiler for ActionScript {
    fn decompile(&self, ir: &MethodIr) -> Result<DecompileResult> {
        self.emit(ir, &Bindings::default(), &mut Budget::default())
    }
}

impl ActionScript {
    pub(crate) fn emit(
        &self,
        ir: &MethodIr,
        bindings: &Bindings,
        budget: &mut Budget,
    ) -> Result<DecompileResult> {
        if !ir.is_ssa {
            return Err(DecompileError::Unsupported(
                "source requires lifted SSA".into(),
            ));
        }
        ir.validate()?;
        let n = ir.value_count();
        if n > budget.limits().values || ir.cfg.blocks.len() > budget.limits().blocks {
            return Err(DecompileError::Limit("IR size"));
        }
        let dom = ir.cfg.dominance(budget)?;
        let mut plan = Lowering::new(self.vm, ir, bindings, n, budget)?.lower(ir, &dom.order)?;
        let source = structure::recover(ir, &dom, &mut plan, budget)?;
        Ok(DecompileResult {
            method_index: ir.method_index,
            name: ir.name.clone(),
            source,
            warnings: plan.warnings,
        })
    }
}

pub(crate) fn indented(text: &str) -> String {
    let mut result = String::new();
    for line in text.lines() {
        if !line.is_empty() {
            result.push_str("    ");
        }
        result.push_str(line);
        result.push('\n');
    }
    result
}

#[derive(Default, Clone)]
pub(crate) enum Exit {
    #[default]
    End,
    Jump(BlockId),
    Branch {
        test: Atom,
        yes: BlockId,
        no: BlockId,
    },
    Switch {
        test: Atom,
        arms: Vec<(Option<String>, BlockId)>,
    },
    Return(Option<String>),
    Throw(String),
}

#[derive(Default, Clone)]
pub(crate) struct BlockCode {
    pub lines: Vec<String>,
    pub exit: Exit,
}

pub(crate) struct Plan {
    pub vm: Vm,
    pub code: Vec<BlockCode>,
    pub declarations: BTreeMap<String, Type>,
    pub moves: HashMap<(BlockId, BlockId), Vec<(String, Atom)>>,
    pub regions: Vec<Region>,
    pub enumeration: HashMap<BlockId, String>,
    pub warnings: Vec<String>,
}

impl Plan {
    fn declare(&mut self, name: &str, ty: &Type) {
        self.declarations
            .entry(name.into())
            .and_modify(|old| *old = old.join(ty))
            .or_insert_with(|| ty.clone());
    }
}

#[derive(Default, Clone)]
struct Value {
    atom: Option<Atom>,
    ty: Type,
    uses: usize,
    last_use: Option<(BlockId, usize)>,
    materialized: bool,
    observable: bool,
    register: Option<u32>,
}

struct Lowering<'a> {
    bindings: &'a Bindings,
    budget: &'a mut Budget,
    plan: Plan,
    values: Vec<Value>,
    locals: HashMap<u32, String>,
    params: HashSet<u32>,
    scopes: Vec<bool>,
}

impl<'a> Lowering<'a> {
    fn new(
        vm: Vm,
        ir: &MethodIr,
        bindings: &'a Bindings,
        n: usize,
        budget: &'a mut Budget,
    ) -> Result<Self> {
        let mut plan = Plan {
            vm,
            code: vec![BlockCode::default(); ir.cfg.blocks.len()],
            declarations: BTreeMap::new(),
            moves: HashMap::new(),
            regions: vec![],
            warnings: vec![],
            enumeration: HashMap::new(),
        };
        let mut values = vec![Value::default(); n];
        let mut locals = HashMap::new();
        let mut params = HashSet::new();
        for block in &ir.cfg.blocks {
            let mut barrier = 0;
            for ins in &block.instructions {
                budget.spend(1)?;
                if let Some(v) = ins.dest()
                    && let Some(ty) = ins.ty()
                {
                    values[v.index()].ty = ty.clone();
                }
                if let I::Phi { incoming, .. } = ins {
                    for &(from, id) in incoming {
                        let v = &mut values[id.index()];
                        v.uses += 1;
                        v.last_use = Some((from, usize::MAX));
                    }
                } else {
                    ins.uses(|id| {
                        let v = &mut values[id.index()];
                        v.uses += 1;
                        v.last_use = Some((block.id, barrier));
                    });
                }
                match ins {
                    I::Region(region) => plan.regions.push(region.clone()),
                    I::Warning(s) => plan.warnings.push(s.clone()),
                    I::Local {
                        register,
                        name,
                        parameter,
                        dest,
                        ..
                    } => {
                        locals.insert(*register, name.clone());
                        if *parameter {
                            params.insert(*register);
                        }
                        values[dest.index()].atom = Some(Atom::new(name));
                        values[dest.index()].register = Some(*register);
                    }
                    _ => {}
                }
                if barrier_instruction(ins) {
                    barrier += 1;
                }
            }
        }
        for ins in ir.instructions() {
            if let I::Phi {
                dest, location, ty, ..
            } = ins
            {
                let name = match location {
                    Location::Register(reg) => {
                        values[dest.index()].register = Some(*reg);
                        locals
                            .get(reg)
                            .ok_or_else(|| invalid("missing register for phi"))?
                            .clone()
                    }
                    _ => {
                        let name = format!("__rffd_join{}", dest.0);
                        plan.declare(&name, ty);
                        name
                    }
                };
                values[dest.index()].atom = Some(Atom::new(name));
            }
        }
        Ok(Self {
            bindings,
            budget,
            plan,
            values,
            locals,
            params,
            scopes: vec![],
        })
    }

    fn read(&mut self, id: SsaValue) -> Result<Atom> {
        let v = self
            .values
            .get(id.index())
            .ok_or_else(|| invalid("unknown SSA value"))?;
        let value = v
            .atom
            .as_ref()
            .ok_or_else(|| invalid("read before SSA definition"))?;
        self.budget.text(value.text.len())?;
        Ok(value.clone())
    }

    fn args(&mut self, expr: &Expr) -> Result<Vec<Atom>> {
        self.budget.spend(expr.args.len())?;
        expr.args.iter().map(|&id| self.read(id)).collect()
    }

    fn render(&mut self, expr: &Expr, args: &[Atom]) -> Result<Atom> {
        let input = expr
            .args
            .first()
            .map_or(&Type::Any, |id| &self.values[id.index()].ty);
        let atom =
            self.bindings
                .render(self.plan.vm, &expr.op, args, input, &mut self.plan.warnings)?;
        self.budget.text(atom.text.len())?;
        Ok(atom)
    }

    fn lower(mut self, ir: &MethodIr, order: &[BlockId]) -> Result<Plan> {
        let mut enumerators = HashMap::new();
        let mut projections = HashMap::new();
        for b in &ir.cfg.blocks {
            for ins in &b.instructions {
                if let I::Def { dest, expr, .. } = ins {
                    match expr.op {
                        O::HasNext(..) if matches!(b.instructions.last(), Some(I::Branch(v)) if v == dest) =>
                        {
                            enumerators.insert(*dest, b.id);
                        }
                        O::EnumerationObject(_) | O::EnumerationIndex(_) => {
                            if let [test] = expr.args.as_slice() {
                                projections.insert(*dest, *test);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        for &id in order {
            let block = &ir.cfg.blocks[id.0];
            let mut code = BlockCode::default();
            let mut barrier = 0;
            for ins in &block.instructions {
                self.budget.spend(1)?;
                match ins {
                    I::Local {
                        register,
                        name,
                        parameter: false,
                        dest,
                        ..
                    } if self.values[dest.index()].uses > 0 => {
                        if self.locals.contains_key(register) {
                            self.plan.declare(name, &Type::Any);
                        }
                    }
                    I::Def { dest, ty, expr, .. } => {
                        let args = self.args(expr)?;
                        if let O::EnumerationObject(reg) | O::EnumerationIndex(reg) = expr.op {
                            let name = self
                                .locals
                                .get(&reg)
                                .ok_or_else(|| invalid("missing enumeration register"))?;
                            let output = &mut self.values[dest.index()];
                            output.register = Some(reg);
                            output.atom = Some(Atom::new(name));
                            continue;
                        }
                        let mut value = if matches!(expr.op, O::NextKey | O::NextValue)
                            && let [object, index] = expr.args.as_slice()
                            && let Some(test) = projections.get(object)
                            && projections.get(index) == Some(test)
                            && let Some(&header) = enumerators.get(test)
                        {
                            let name = format!("__rffd_item{}", test.0);
                            let keyword = if expr.op == O::NextValue {
                                "for each"
                            } else {
                                "for"
                            };
                            let object = args
                                .first()
                                .ok_or_else(|| invalid("missing enumeration object"))?;
                            let spelling = format!("{keyword} (var {name}:* in {})", object.text);
                            if self
                                .plan
                                .enumeration
                                .insert(header, spelling.clone())
                                .is_some_and(|other| other != spelling)
                            {
                                return Err(DecompileError::Unsupported(
                                    "mixed key/value enumeration".into(),
                                ));
                            }
                            Atom::new(name)
                        } else {
                            self.render(expr, &args)?
                        };
                        let output = &mut self.values[dest.index()];
                        let observable = !pure(&expr.op);
                        output.observable = observable;
                        match expr.op {
                            O::Store(reg) => {
                                output.register = Some(reg);
                                let name = self
                                    .locals
                                    .get(&reg)
                                    .ok_or_else(|| invalid("missing register name"))?;
                                if !matches!(
                                    value.kind,
                                    Kind::Activation | Kind::Catch | Kind::Class
                                ) {
                                    if !self.params.contains(&reg) {
                                        self.plan.declare(name, ty);
                                    }
                                    if name != &value.text {
                                        code.lines.push(format!("{name} = {};", value.text));
                                    }
                                    value = Atom::new(name);
                                }
                                output.materialized = true;
                            }
                            O::Kill(reg) => {
                                output.register = Some(reg);
                            }
                            _ if output.uses == 0 => {
                                if observable && !value.text.is_empty() {
                                    code.lines.push(format!("{};", value.text));
                                }
                            }
                            _ if matches!(
                                value.kind,
                                Kind::Scope | Kind::Activation | Kind::Class | Kind::Catch
                            ) => {}
                            _ => {
                                let delayed = output.last_use.is_some_and(|(b, at)| {
                                    b != id
                                        || at != usize::MAX
                                            && at > barrier + usize::from(barrier_instruction(ins))
                                });
                                let reusable = matches!(
                                    expr.op,
                                    O::Const(_) | O::Name(_) | O::Caught(_) | O::HasNext(..)
                                );
                                if !reusable
                                    && (output.uses > 1 || delayed || value.text.len() > 1024)
                                {
                                    let name = format!("__rffd_tmp{}", dest.0);
                                    self.plan.declare(&name, ty);
                                    code.lines.push(format!("{name} = {};", value.text));
                                    value = Atom::new(name);
                                    output.materialized = true;
                                }
                            }
                        }
                        output.atom = Some(value);
                    }
                    I::Effect { expr, .. } => self.statement(&mut code.lines, expr)?,
                    I::Branch(condition) => {
                        code.exit = Exit::Branch {
                            test: self.read(*condition)?,
                            yes: block
                                .successor(Edge::TrueBranch)
                                .ok_or_else(|| invalid("missing true edge"))?,
                            no: block
                                .successor(Edge::FalseBranch)
                                .ok_or_else(|| invalid("missing false edge"))?,
                        };
                    }
                    I::Switch(index) => {
                        let mut arms = vec![];
                        for (target, kind) in block.normal_edges() {
                            match kind {
                                Edge::SwitchDefault => arms.push((None, target)),
                                Edge::SwitchCase(n) => arms.push((Some(n.to_string()), target)),
                                _ => return Err(invalid("invalid switch edge")),
                            }
                        }
                        code.exit = Exit::Switch {
                            test: self.read(*index)?,
                            arms,
                        };
                    }
                    I::Return { value } => {
                        code.exit = Exit::Return(
                            value.map(|id| self.read(id).map(|a| a.text)).transpose()?,
                        );
                    }
                    I::Throw(value) => code.exit = Exit::Throw(self.read(*value)?.text),
                    _ => {}
                }
                if barrier_instruction(ins) {
                    barrier += 1;
                }
            }
            if matches!(code.exit, Exit::End) {
                let mut successors = block.normal_edges();
                if let Some((dst, _)) = successors.next() {
                    if successors.next().is_some() {
                        return Err(invalid("multiple successors without terminator"));
                    }
                    code.exit = Exit::Jump(dst);
                }
            }
            self.plan.code[id.0] = code;
        }
        for block in &ir.cfg.blocks {
            for ins in &block.instructions {
                let I::Phi {
                    dest,
                    location,
                    incoming,
                    ..
                } = ins
                else {
                    continue;
                };
                if self.values[dest.index()].uses == 0 {
                    continue;
                }
                let target = self.read(*dest)?.text;
                for &(from, value) in incoming {
                    if let Location::Register(reg) = location
                        && self.values[value.index()].register == Some(*reg)
                    {
                        continue;
                    }
                    let arg = self.read(value)?;
                    if arg.text != target {
                        self.plan
                            .moves
                            .entry((from, block.id))
                            .or_default()
                            .push((target.clone(), arg));
                    }
                }
            }
        }
        Ok(self.plan)
    }

    fn statement(&mut self, lines: &mut Vec<String>, expr: &Expr) -> Result<()> {
        let args = self.args(expr)?;
        let child = |id| self.bindings.nested(id).map(indented);
        let line = match &expr.op {
            O::Discard => {
                let Some(id) = expr.args.first() else {
                    return Err(invalid("discard without argument"));
                };
                let value = &self.values[id.index()];
                if !value.observable || value.materialized {
                    return Ok(());
                }
                format!("{};", args[0].text)
            }
            O::Function { block, .. } => self.bindings.nested(*block)?.trim_end().into(),
            O::With(block) => {
                let scope = args.first().ok_or_else(|| invalid("with without scope"))?;
                format!("with ({}) {{\n{}}}", scope.text, child(*block)?)
            }
            O::Try {
                body,
                catch,
                finally,
            } => {
                let mut text = format!("try {{\n{}}}", child(*body)?);
                if let Some((name, id)) = catch {
                    text.push_str(&format!(" catch ({name}) {{\n{}}}", child(*id)?));
                }
                if let Some(id) = finally {
                    text.push_str(&format!(" finally {{\n{}}}", child(*id)?));
                }
                text
            }
            O::PushScope => {
                self.scopes.push(false);
                return Ok(());
            }
            O::PushWith => {
                self.scopes.push(true);
                format!(
                    "with ({}) {{",
                    args.first().ok_or_else(|| invalid("missing scope"))?.text
                )
            }
            O::PopWith if self.scopes.pop() == Some(true) => "}".into(),
            O::PopWith => return Ok(()),
            _ => {
                let value = self.render(expr, &args)?;
                if value.text.is_empty() {
                    return Ok(());
                }
                if let O::Set(Property::Named(name)) = &expr.op
                    && args.first().is_some_and(|v| v.kind == Kind::Activation)
                    && !self.locals.values().any(|n| n == &crate::identifier(name))
                {
                    self.plan.declare(&crate::identifier(name), &Type::Any);
                }
                format!("{};", value.text)
            }
        };
        self.budget.text(line.len())?;
        lines.push(line);
        Ok(())
    }
}

fn invalid(message: &str) -> DecompileError {
    DecompileError::Invalid(message.into())
}

fn pure(op: &O) -> bool {
    matches!(
        op,
        O::Const(_)
            | O::Copy
            | O::Store(_)
            | O::Kill(_)
            | O::Scope
            | O::OuterScope(_)
            | O::Find { .. }
            | O::Caught(_)
            | O::CatchScope(_)
            | O::NewClass(_)
            | O::Activation
            | O::Closure(_)
            | O::Name(_)
    )
}

fn barrier_instruction(ins: &I) -> bool {
    match ins {
        I::Effect { expr, .. } => !matches!(expr.op, O::Discard | O::PopWith | O::PushScope),
        I::Def { expr, .. } => matches!(
            expr.op,
            O::Store(_)
                | O::Kill(_)
                | O::Call
                | O::CallProperty(_)
                | O::CallStatic(_)
                | O::CallWithReceiver
                | O::Construct
                | O::ConstructProperty(_)
                | O::Delete(_)
                | O::Intrinsic(_)
        ),
        _ => false,
    }
}
