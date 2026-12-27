use crate::{
    Budget, DecompileError, IrInstruction as I, MethodIr, Operation as O, Result, SourceFile,
    SourceOptions, SourceReport,
    emit::indented,
    expr::Bindings,
    identifier, lift_body,
    names::{package, quoted},
    type_name,
};
use rffd_core::{
    Vm,
    abc::{Abc, Class, Constant, MethodKind, Pool, Signature, Trait, TraitKind},
};
use std::collections::{HashMap, HashSet};

struct Program<'a> {
    abc: &'a Abc<'a>,
    options: &'a SourceOptions<'a>,
    report: &'a mut SourceReport,
    bindings: Bindings,
    processed: HashSet<usize>,
    visiting: HashSet<usize>,
    remaining: usize,
}

struct Function {
    params: String,
    result: String,
    body: String,
}

impl Function {
    fn format(&self, name: &str, constructor: bool, declaration: bool) -> String {
        let tag = if constructor {
            String::new()
        } else {
            format!(":{}", self.result)
        };
        let head = format!("function {name}({}){tag}", self.params);
        if declaration {
            format!("{head};")
        } else {
            format!("{head} {{\n{}}}", indented(&self.body))
        }
    }
}

pub(crate) fn recover(
    data: &[u8],
    options: &SourceOptions<'_>,
    report: &mut SourceReport,
) -> Result<()> {
    let (abc, error) = Abc::parse_partial(data);
    let mut program = Program {
        abc: &abc,
        options,
        report,
        bindings: Bindings::default(),
        processed: HashSet::new(),
        visiting: HashSet::new(),
        remaining: 64 << 20,
    };
    let mut traits = HashMap::new();
    for script in &abc.scripts {
        for t in &script.traits {
            if let TraitKind::Class(id) = t.kind {
                traits.insert(id, t);
            }
        }
    }
    for (i, class) in abc.classes.iter().enumerate() {
        let name = type_name(&abc.pool, class.name)
            .map(|ty| ty.name().to_string())
            .unwrap_or_else(|_| format!("Class{i}"));
        program.charge(name.len())?;
        program.bindings.classes.insert(i, name);
    }
    for t in abc
        .classes
        .iter()
        .flat_map(|c| c.statics.traits.iter().chain(&c.instance.traits))
        .chain(abc.scripts.iter().flat_map(|s| s.traits.iter()))
    {
        if let TraitKind::Method { index, .. } = t.kind
            && let Ok((_, name)) = abc.pool.parts(t.name)
        {
            let name = identifier(name);
            program.charge(name.len())?;
            program.bindings.methods.insert(index, name);
        }
    }
    for (i, class) in abc.classes.iter().enumerate() {
        let file = program
            .class(class, traits.get(&i).copied())
            .unwrap_or_else(|e| SourceFile {
                name: format!("Class{i}"),
                source: program.report.stub(None, e),
            });
        program.add(file)?;
    }
    for (i, script) in abc.scripts.iter().enumerate() {
        let mut source = String::new();
        for t in &script.traits {
            if matches!(t.kind, TraitKind::Class(_)) {
                continue;
            }
            let ns = abc
                .pool
                .parts(t.name)
                .map(|(ns, _)| package(ns))
                .unwrap_or_default();
            let item = program
                .member(t, None, false, false)
                .unwrap_or_else(|e| program.report.stub(None, e));
            let text = wrap(&ns, &item);
            program.charge(text.len())?;
            source.push_str(&text);
        }
        let init = program.function(script.initializer, None, false);
        source.push_str(&init.body);
        if !source.trim().is_empty() {
            program.add(SourceFile {
                name: format!("script_{i}"),
                source,
            })?;
        }
    }
    for body in &abc.bodies {
        if !program.processed.contains(&body.method) {
            let name = format!("method_{}", body.method);
            let function = program.function(body.method, None, false);
            program.add(SourceFile {
                source: function.format(&name, false, false) + "\n",
                name,
            })?;
        }
    }
    if let Some(error) = error {
        return Err(error.into());
    }
    Ok(())
}

fn wrap(ns: &str, text: &str) -> String {
    let prefix = if ns.is_empty() {
        String::new()
    } else {
        format!(" {ns}")
    };
    format!("package{prefix} {{\n{}}}\n", indented(text))
}

fn access(pool: &Pool<'_>, name: u32) -> &'static str {
    match pool.namespace_kind(name) {
        Some(5) => "private ",
        Some(0x18 | 0x1a) => "protected ",
        Some(0x17) => "internal ",
        _ => "public ",
    }
}

fn literal(pool: &Pool<'_>, c: Constant) -> Result<String> {
    Ok(match c.kind {
        1 => quoted(pool.string(c.index)?),
        5 | 8 | 0x16..=0x1a => format!("new Namespace({})", quoted(pool.namespace(c.index)?)),
        _ => pool.literal(c)?,
    })
}

fn signature(
    pool: &Pool<'_>,
    sig: &Signature,
    ir: Option<&MethodIr>,
    budget: &mut Budget,
) -> Result<(String, String)> {
    let mut params = Vec::new();
    let mut locals = HashMap::new();
    if let Some(ir) = ir {
        for i in ir.instructions() {
            if let I::Local {
                register,
                name,
                parameter: true,
                ..
            } = i
            {
                locals.insert(*register as usize, name.as_str());
            }
        }
    }
    let required = sig
        .param_types
        .len()
        .checked_sub(sig.optional.len())
        .ok_or("invalid optional count".to_string())?;
    for (i, &ty) in sig.param_types.iter().enumerate() {
        budget.spend(1)?;
        let name = if let Some(name) = locals.get(&(i + 1)) {
            name.to_string()
        } else if let Some(&idx) = sig.param_names.get(i).filter(|&&n| n != 0) {
            identifier(pool.identifier(idx)?)
        } else {
            format!("arg{}", i + 1)
        };
        let mut arg = format!("{name}:{}", type_name(pool, ty)?.name());
        if let Some(index) = i.checked_sub(required) {
            arg.push_str(" = ");
            arg.push_str(&literal(pool, sig.optional[index])?);
        }
        budget.text(arg.len())?;
        params.push(arg);
    }
    if sig.flags & 4 != 0 {
        let rest = locals
            .get(&(sig.param_types.len() + 1))
            .copied()
            .unwrap_or("rest");
        params.push(format!("...{rest}"));
    }
    Ok((
        params.join(", "),
        type_name(pool, sig.return_type)?.name().to_owned(),
    ))
}

impl Program<'_> {
    fn charge(&mut self, size: usize) -> Result<()> {
        self.remaining = self
            .remaining
            .checked_sub(size)
            .ok_or(DecompileError::Limit("ABC source size"))?;
        Ok(())
    }

    fn add(&mut self, file: SourceFile) -> Result<()> {
        self.charge(file.source.len() + file.name.len())?;
        self.report.files.push(file);
        Ok(())
    }

    fn metadata(&mut self, t: &Trait) -> Result<String> {
        let pool = &self.abc.pool;
        let mut text = String::new();
        for &i in &t.metadata {
            let meta = self
                .abc
                .metadata
                .get(i as usize)
                .ok_or("invalid metadata".to_string())?;
            let name = identifier(pool.identifier(meta.name)?);
            let mut items = Vec::new();
            for &(key, value) in &meta.items {
                let mut item = String::new();
                if key != 0 {
                    item.push_str(&identifier(pool.identifier(key)?));
                    item.push('=');
                }
                item.push_str(&quoted(pool.identifier(value)?));
                self.charge(item.len() + 2)?;
                items.push(item);
            }
            self.charge(name.len() + 6)?;
            if items.is_empty() {
                text.push_str(&format!("[{name}]\n"));
            } else {
                text.push_str(&format!("[{name}({})]\n", items.join(", ")));
            }
        }
        Ok(text)
    }

    fn class(&mut self, class: &Class, t: Option<&Trait>) -> Result<SourceFile> {
        let pool = &self.abc.pool;
        let (ns, name) = pool.parts(class.name)?;
        let name = identifier(name);
        let mut header = t.map(|t| self.metadata(t)).transpose()?.unwrap_or_default();
        header.push_str(access(pool, class.name));
        let interface = class.flags & 4 != 0;
        if interface {
            header.push_str("interface ");
        } else {
            if class.flags & 2 != 0 {
                header.push_str("final ");
            }
            if class.flags & 1 == 0 {
                header.push_str("dynamic ");
            }
            header.push_str("class ");
        }
        header.push_str(&name);
        if !interface && class.base != 0 {
            let base = type_name(pool, class.base)?;
            if base.name() != "Object" {
                header.push_str(&format!(" extends {}", base.name()));
            }
        }
        for (i, &ty) in class.interfaces.iter().enumerate() {
            header.push_str(match (i, interface) {
                (0, true) => " extends ",
                (0, false) => " implements ",
                _ => ", ",
            });
            let ty = type_name(pool, ty)?;
            self.charge(ty.name().len())?;
            header.push_str(ty.name());
        }
        let mut members = Vec::new();
        let mut static_body = if interface {
            self.processed
                .extend([class.statics.initializer, class.instance.initializer]);
            String::new()
        } else {
            self.function(class.statics.initializer, Some(class), false)
                .body
        };
        for (is_static, scope) in [(true, &class.statics), (false, &class.instance)] {
            for t in &scope.traits {
                let mut item = self
                    .member(t, Some(class), is_static, interface)
                    .unwrap_or_else(|e| self.report.stub(None, e));
                if is_static
                    && let TraitKind::Slot { value, .. } = t.kind
                    && let Ok((_, field)) = pool.parts(t.name)
                {
                    let prefix = format!("{} = ", identifier(field));
                    if let Some((line, rest)) = static_body.split_once('\n')
                        && let Some(rhs) =
                            line.strip_prefix(&prefix).and_then(|s| s.strip_suffix(';'))
                        && (value.is_none() || item.ends_with(&format!(" = {rhs};")))
                    {
                        if value.is_none() {
                            item = format!("{} = {rhs};", item.trim_end_matches(';'));
                        }
                        static_body = rest.into();
                    }
                }
                self.charge(item.len())?;
                members.push(item);
            }
            if is_static && !interface {
                if !static_body.trim().is_empty() {
                    members.push(std::mem::take(&mut static_body));
                }
                let constructor = self.function(class.instance.initializer, Some(class), false);
                members.push(format!("public {}", constructor.format(&name, true, false)));
            }
        }
        let body = indented(&members.join("\n\n"));
        Ok(SourceFile {
            name,
            source: wrap(&package(ns), &format!("{header} {{\n{body}}}")),
        })
    }

    fn member(
        &mut self,
        t: &Trait,
        owner: Option<&Class>,
        is_static: bool,
        interface: bool,
    ) -> Result<String> {
        let pool = &self.abc.pool;
        let name = identifier(pool.parts(t.name)?.1);
        let mut item = self.metadata(t)?;
        if !interface {
            if t.is_override {
                item.push_str("override ");
            }
            item.push_str(access(pool, t.name));
            if is_static {
                item.push_str("static ");
            }
            if t.is_final && !is_static {
                item.push_str("final ");
            }
        }
        match t.kind {
            TraitKind::Slot {
                ty,
                constant,
                value,
            } => {
                item.push_str(if constant { "const " } else { "var " });
                item.push_str(&format!("{name}:{}", type_name(pool, ty)?.name()));
                if let Some(value) = value {
                    item.push_str(" = ");
                    item.push_str(&literal(pool, value)?);
                }
                item.push(';');
            }
            TraitKind::Method { index, kind } => {
                let name = match kind {
                    MethodKind::Getter => format!("get {name}"),
                    MethodKind::Setter => format!("set {name}"),
                    _ => name,
                };
                let native = self
                    .abc
                    .signatures
                    .get(index)
                    .is_some_and(|s| s.flags & 32 != 0);
                if native && !interface {
                    item.push_str("native ");
                }
                let declaration = interface || native;
                let method = self.function(index, owner, declaration);
                item.push_str(&method.format(&name, false, declaration));
            }
            TraitKind::Class(_) => {
                return Err(DecompileError::Unsupported("nested class trait".into()));
            }
        }
        Ok(item)
    }

    fn function(&mut self, index: usize, owner: Option<&Class>, declaration: bool) -> Function {
        if self.processed.insert(index) && !declaration {
            self.report.methods += 1;
        }
        let mut budget = Budget::new(self.options.limits);
        let ir = if declaration {
            Ok(None)
        } else {
            self.abc
                .body(index)
                .ok_or_else(|| DecompileError::Invalid("missing body".into()))
                .and_then(|body| lift_body(self.abc, body, owner, &mut budget))
                .map(Some)
        };
        let signature = self
            .abc
            .signatures
            .get(index)
            .ok_or_else(|| DecompileError::Invalid("invalid method".into()))
            .and_then(|sig| {
                signature(
                    &self.abc.pool,
                    sig,
                    ir.as_ref().ok().and_then(Option::as_ref),
                    &mut budget,
                )
            });
        let (params, result) = signature.unwrap_or_else(|e| {
            self.report.note(Some(index), true, &e.to_string());
            (String::new(), "*".into())
        });
        let body = ir
            .and_then(|ir| {
                let Some(mut ir) = ir else {
                    return Ok(String::new());
                };
                if self.visiting.len() >= 16 || !self.visiting.insert(index) {
                    return Err(DecompileError::Limit("recursive closure"));
                }
                let result = self.emit(&mut ir, owner, &mut budget);
                self.visiting.remove(&index);
                result
            })
            .unwrap_or_else(|e| self.report.stub(Some(index), e));
        Function {
            params,
            result,
            body,
        }
    }

    fn emit(
        &mut self,
        ir: &mut MethodIr,
        owner: Option<&Class>,
        budget: &mut Budget,
    ) -> Result<String> {
        for ins in ir.instructions() {
            if let I::Def { expr, .. } = ins
                && let O::Closure(child) = expr.op
                && !self.bindings.nested.contains_key(&child)
            {
                if self.visiting.contains(&child) {
                    return Err(DecompileError::Invalid("cyclic closure".into()));
                }
                let function = self.function(child, owner, false);
                let source = function.format("", false, false);
                self.charge(source.len())?;
                self.bindings.nested.insert(child, source);
            }
        }
        self.options
            .emit(ir, Vm::Avm2, &self.bindings, budget, self.report)
    }
}
