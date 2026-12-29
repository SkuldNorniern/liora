//! ES modules on top of the realm's classic-script machinery.
//!
//! Each module becomes a strict generator function
//! `function* (ns, dep0, dep1, ...) { <export getters>; yield; <body> }`:
//!
//! - `ns` is the module's own namespace object. Its exports are getters
//!   closing over the module's bindings, so importers always see the
//!   current value (live bindings).
//! - Each import of a binding becomes a property read on the exporting
//!   module's namespace, so imports are live and read-only.
//! - The first `next()` runs only the prologue, which defines the getters
//!   with function declarations already hoisted. That is module linking:
//!   every module in a graph is linked before any of them runs, so cycles
//!   see each other's hoisted functions.
//! - The second `next()` evaluates the body. Modules with top-level
//!   `await` are async generators, and the graph awaits them in order.

use crate::fast_hash::{HashMap, HashSet};

use crate::diagnostics::Span;
use crate::frontend::ast::*;

/// Node ids for synthetic nodes, clear of the parser's and of global code's.
const SYNTHETIC: u32 = (1 << 31) | (1 << 29);

/// What a module requires, in order: each specifier with its phase once, as the spec lists requests.
pub fn evaluation_requests(module: &Module) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    let mut push = |specifier: &str, deferred: bool| {
        if !out.iter().any(|(s, d)| s == specifier && *d == deferred) {
            out.push((specifier.to_string(), deferred));
        }
    };
    for item in &module.items {
        match item {
            ModuleItem::Import(import) => push(&import.specifier, import.phase == ImportPhase::Defer),
            ModuleItem::Export(ExportDecl::Named { from: Some(from), .. }) | ModuleItem::Export(ExportDecl::All { from, .. }) => push(from, false),
            _ => {}
        }
    }
    out
}

/// The `type` import attribute each requested specifier carries (empty for none). Only
/// `json` and `text` are supported.
pub fn request_kinds(module: &Module) -> Result<HashMap<String, String>, String> {
    let mut kinds: HashMap<String, String> = HashMap::default();
    let mut note = |specifier: &str, attributes: &[(String, String)]| -> Result<(), String> {
        let mut kind = String::new();
        for (key, value) in attributes {
            if key != "type" || !matches!(value.as_str(), "json" | "text") {
                return Err(format!("unsupported import attribute '{key}: {value}'"));
            }
            kind = value.clone();
        }
        kinds.entry(specifier.to_string()).or_insert(kind);
        Ok(())
    };
    for item in &module.items {
        if let ModuleItem::Import(import) = item {
            note(&import.specifier, &import.attributes)?;
        }
    }
    for (specifier, attributes) in &module.export_attributes {
        note(specifier, attributes)?;
    }
    Ok(kinds)
}

/// The specifiers a module requests, in source order, without duplicates.
pub fn requests(module: &Module) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |s: &str| {
        if !out.iter().any(|o| o == s) {
            out.push(s.to_string());
        }
    };
    for item in &module.items {
        match item {
            ModuleItem::Import(import) => push(&import.specifier),
            ModuleItem::Export(ExportDecl::Named { from: Some(from), .. }) | ModuleItem::Export(ExportDecl::All { from, .. }) => push(from),
            _ => {}
        }
    }
    out
}

/// Where an imported local name reads from: a dependency parameter and,
/// for a binding import, the exported name (`None` for `* as ns`).
#[derive(Clone)]
struct ImportTarget {
    dependency: String,
    name: Option<String>,
}

pub fn dependency_parameter(index: usize) -> String {
    format!("__liora_dep{index}")
}

pub const NAMESPACE_PARAMETER: &str = "__liora_ns";

/// The module's `import.meta` object, passed after the dependencies.
pub const META_PARAMETER: &str = "__liora_meta";

pub const DEFAULT_BINDING: &str = "__liora_default";

pub(crate) fn hoisted_names_of(statement: &Statement, out: &mut HashSet<String>) {
    hoisted_names(statement, out);
}

/// The module as a generator function expression, given the order of its
/// dependency parameters (`requests` order). Also reports whether it uses
/// top-level `await`.
pub fn wrap(module: Module, info: &super::module_link::ModuleInfo) -> Result<(FunctionExprData, bool), String> {
    let specifiers = requests(&module);
    let dependency = |specifier: &str| dependency_parameter(specifiers.iter().position(|s| s == specifier).unwrap_or(0));
    let mut imports: HashMap<String, ImportTarget> = HashMap::default();
    let mut deferred_bindings: Vec<(String, String)> = Vec::new();
    let mut body: Vec<Statement> = Vec::new();
    for item in module.items {
        match item {
            ModuleItem::Statement(statement) => body.push(statement),
            ModuleItem::Import(import) => {
                let dep = dependency(&import.specifier);
                if let Some(local) = import.default {
                    imports.insert(local, ImportTarget { dependency: dep.clone(), name: Some("default".into()) });
                }
                if let Some(local) = import.namespace {
                    if import.phase == ImportPhase::Defer {
                        let deferred = format!("__liora_deferred_{}", deferred_bindings.len());
                        deferred_bindings.push((deferred.clone(), dep.clone()));
                        imports.insert(local, ImportTarget { dependency: deferred, name: None });
                    } else {
                        imports.insert(local, ImportTarget { dependency: dep.clone(), name: None });
                    }
                }
                for (imported, local) in import.named {
                    imports.insert(local, ImportTarget { dependency: dep.clone(), name: Some(imported) });
                }
            }
            ModuleItem::Export(ExportDecl::Declaration(statement)) | ModuleItem::Export(ExportDecl::DefaultDeclaration(statement)) => body.push(statement),
            ModuleItem::Export(ExportDecl::Default(expression)) => {
                body.push(Statement::LetDecl(LetDeclStmt {
                    id: NodeId(SYNTHETIC),
                    span: expression.span(),
                    declarations: vec![VarDeclarator {
                        id: NodeId(SYNTHETIC + 1),
                        span: expression.span(),
                        binding: Binding::Ident(DEFAULT_BINDING.into()),
                        init: Some(Box::new(expression)),
                    }],
                }));
            }
            ModuleItem::Export(_) => {}
        }
    }

    let exported: HashSet<&str> = info.locals.iter().map(|(_, local)| local.as_str()).collect();
    let mut lexical: HashSet<String> = HashSet::default();
    let mut ordered: Vec<Statement> = Vec::with_capacity(body.len());
    for statement in body {
        let names: Vec<String> = match &statement {
            Statement::LetDecl(_) | Statement::ConstDecl(_) | Statement::ClassDecl(_) => {
                declared_names(&statement).into_iter().filter(|name| exported.contains(name.as_str())).collect()
            }
            _ => Vec::new(),
        };
        ordered.push(statement);
        for name in names {
            let marker = ready_marker(&name);
            let source = format!("{marker} = true;");
            if let Some(initialized) = crate::frontend::Parser::new(&source).parse().ok().and_then(|script| script.body.into_iter().next()) {
                ordered.push(initialized);
            }
            lexical.insert(name);
        }
    }
    let mut fresh = SYNTHETIC + 1000;
    let body = crate::frontend::dispose_module_body(ordered, &module.using, &mut fresh);
    let mut prologue = String::new();
    for (name, dep) in &deferred_bindings {
        prologue.push_str(&format!("var {name} = __liora_defer({dep});\n"));
    }
    let mut registered: HashSet<&str> = HashSet::default();
    for (_, local) in &info.locals {
        if !registered.insert(local) {
            continue;
        }
        if lexical.contains(local) {
            let marker = ready_marker(local);
            prologue.push_str(&format!("var {marker} = false;\n"));
            prologue.push_str(&format!(
                "__liora_local({NAMESPACE_PARAMETER}, {}, function () {{ if (!{marker}) throw new ReferenceError({}); return {local}; }});\n",
                js_string(local),
                js_string(&format!("{local} is not initialized"))
            ));
        } else {
            prologue.push_str(&format!("__liora_local({NAMESPACE_PARAMETER}, {}, function () {{ return {local}; }});\n", js_string(local)));
        }
    }
    if info.locals.iter().any(|(exported, local)| exported == "default" && local == DEFAULT_BINDING) && info.hoisted_default {
        prologue.push_str(&format!("Object.defineProperty({DEFAULT_BINDING}, \"name\", {{ value: \"default\" }});\n"));
    }
    let parameters: Vec<String> = std::iter::once(NAMESPACE_PARAMETER.to_string())
        .chain((0..specifiers.len()).map(dependency_parameter))
        .chain(std::iter::once(META_PARAMETER.to_string()))
        .collect();
    let template = format!("function* __liora_module__({}) {{ \"use strict\";\n{prologue}yield;\n}}", parameters.join(", "));
    let script = crate::frontend::Parser::new(&template).parse().map_err(|e| e.message)?;
    let Some(Statement::FunctionDecl(mut function)) = script.body.into_iter().next() else {
        return Err("module template did not parse".into());
    };
    let Statement::Block(block) = std::rc::Rc::make_mut(&mut function.body) else {
        return Err("module template has no body".into());
    };
    block.body.extend(body);

    let mut rewriter = Rewriter { imports, scopes: Vec::new(), function_depth: 0, top_level_await: false, async_stack: Vec::new(), plain_depth: 0, error: None };
    rewriter.function_body(&mut function.params, std::rc::Rc::make_mut(&mut function.body));
    if let Some(error) = rewriter.error.take() {
        return Err(error);
    }
    let is_async = rewriter.top_level_await;
    Ok((
        FunctionExprData {
            class_ctor: false,
            id: function.id,
            source: None,
            span: function.span,
            name: None,
            params: function.params,
            body: function.body,
            is_generator: true,
            is_async,
            inferred_name: false,
            is_arrow: false,
            is_method: false,
            contains_arrow: false,
            has_eval: false,
        },
        is_async,
    ))
}

fn ready_marker(name: &str) -> String {
    let escaped: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '$' { c.to_string() } else { format!("_{:x}_", c as u32) }).collect();
    format!("__liora_ready_{escaped}")
}

pub fn js_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c == '$' || c == '_' || unicode_ident::is_xid_start(c))
        && chars.all(|c| c == '$' || c == '_' || c == '\u{200c}' || c == '\u{200d}' || unicode_ident::is_xid_continue(c))
}

fn member_source(object: &str, name: &str) -> String {
    if is_identifier(name) { format!("{object}.{name}") } else { format!("{object}[{}]", js_string(name)) }
}

/// Names a declaration statement binds.
fn declared_names(statement: &Statement) -> Vec<String> {
    let from = |declarations: &[VarDeclarator]| -> Vec<String> {
        declarations.iter().flat_map(|d| d.binding.names().into_iter().map(str::to_string)).collect()
    };
    match statement {
        Statement::VarDecl(d) => from(&d.declarations),
        Statement::LetDecl(d) => from(&d.declarations),
        Statement::ConstDecl(d) => from(&d.declarations),
        Statement::FunctionDecl(f) => vec![f.name.clone()],
        Statement::ClassDecl(c) => vec![c.name.clone()],
        _ => Vec::new(),
    }
}

/// `var` names and function declarations a function body hoists, not
/// looking into nested functions.
fn hoisted_names(statement: &Statement, out: &mut HashSet<String>) {
    match statement {
        Statement::VarDecl(d) => {
            for declarator in &d.declarations {
                out.extend(declarator.binding.names().into_iter().map(str::to_string));
            }
        }
        Statement::FunctionDecl(f) => {
            out.insert(f.name.clone());
        }
        Statement::Block(b) => b.body.iter().for_each(|s| hoisted_names(s, out)),
        Statement::Labeled(l) => hoisted_names(&l.body, out),
        Statement::If(i) => {
            hoisted_names(&i.then_branch, out);
            if let Some(e) = &i.else_branch {
                hoisted_names(e, out);
            }
        }
        Statement::With(w) => hoisted_names(&w.body, out),
        Statement::While(w) => hoisted_names(&w.body, out),
        Statement::DoWhile(d) => hoisted_names(&d.body, out),
        Statement::For(f) => {
            if let Some(init) = &f.init {
                hoisted_names(init, out);
            }
            hoisted_names(&f.body, out);
        }
        Statement::ForIn(f) => {
            for_left_var_names(&f.left, out);
            hoisted_names(&f.body, out);
        }
        Statement::ForOf(f) => {
            for_left_var_names(&f.left, out);
            hoisted_names(&f.body, out);
        }
        Statement::Try(t) => {
            hoisted_names(&t.body, out);
            if let Some(c) = &t.catch_body {
                hoisted_names(c, out);
            }
            if let Some(f) = &t.finally_body {
                hoisted_names(f, out);
            }
        }
        Statement::Switch(s) => s.cases.iter().flat_map(|c| &c.body).for_each(|s| hoisted_names(s, out)),
        _ => {}
    }
}

fn for_left_var_names(left: &ForInOfLeft, out: &mut HashSet<String>) {
    match left {
        ForInOfLeft::VarDecl(n) => {
            out.insert(n.clone());
        }
        ForInOfLeft::VarBinding(b) => out.extend(b.names().into_iter().map(str::to_string)),
        _ => {}
    }
}

/// `let`, `const`, `class` and (block-level) function names declared
/// directly in a statement list.
fn lexical_names(statements: &[Statement]) -> HashSet<String> {
    let mut out = HashSet::default();
    for statement in statements {
        match statement {
            Statement::LetDecl(_) | Statement::ConstDecl(_) | Statement::ClassDecl(_) | Statement::FunctionDecl(_) => {
                out.extend(declared_names(statement));
            }
            _ => {}
        }
    }
    out
}

fn param_names(params: &[Param]) -> Vec<String> {
    params
        .iter()
        .flat_map(|param| match param {
            Param::Ident(n) | Param::Default(n, _) | Param::Rest(n) => vec![n.clone()],
            Param::RestPattern(b) => b.names().into_iter().map(str::to_string).collect(),
            Param::ObjectPattern(p) | Param::ObjectPatternDefault(p, _) => {
                Binding::ObjectPattern(p.clone()).names().into_iter().map(str::to_string).collect()
            }
            Param::ArrayPattern(e) | Param::ArrayPatternDefault(e, _) => {
                Binding::ArrayPattern(e.clone()).names().into_iter().map(str::to_string).collect()
            }
        })
        .collect()
}

/// Replaces unshadowed references to imported names with reads from the
/// exporting module's namespace.
struct Rewriter {
    imports: HashMap<String, ImportTarget>,
    scopes: Vec<HashSet<String>>,
    function_depth: usize,
    top_level_await: bool,
    /// Whether each function around the code being read is async.
    async_stack: Vec<bool>,
    /// How many functions other than arrows are around the code being read.
    plain_depth: usize,
    error: Option<String>,
}

impl Rewriter {
    fn shadowed(&self, name: &str) -> bool {
        self.scopes.iter().any(|scope| scope.contains(name))
    }

    fn replacement(&self, name: &str, span: Span) -> Option<Expression> {
        if self.shadowed(name) {
            return None;
        }
        let target = self.imports.get(name)?;
        let object = Expression::Identifier(IdentifierExpr { id: NodeId(SYNTHETIC), span, name: target.dependency.clone() });
        Some(match &target.name {
            None => object,
            Some(exported) => Expression::Member(MemberExpr {
                id: NodeId(SYNTHETIC),
                span,
                object: Box::new(object),
                property: if is_identifier(exported) {
                    MemberProperty::Identifier(exported.clone())
                } else {
                    MemberProperty::Expression(Box::new(Expression::Literal(LiteralExpr {
                        id: NodeId(SYNTHETIC),
                        span,
                        value: LiteralValue::String(exported.clone()),
                        legacy_octal: false,
                    })))
                },
                optional: false,
            }),
        })
    }

    /// An assignment target: a namespace import is a binding nothing can write, which a
    /// read-only property stands for.
    fn target(&mut self, target: &mut Expression) {
        if let Expression::Identifier(identifier) = target
            && !self.shadowed(&identifier.name)
            && self.imports.get(&identifier.name).is_some_and(|import| import.name.is_none())
        {
            let span = identifier.span;
            *target = Expression::Member(MemberExpr {
                id: NodeId(SYNTHETIC),
                span,
                object: Box::new(Expression::Identifier(IdentifierExpr { id: NodeId(SYNTHETIC), span, name: "__liora_readonly".into() })),
                property: MemberProperty::Identifier("binding".into()),
                optional: false,
            });
            return;
        }
        self.expression(target);
    }

    fn with_scope(&mut self, names: HashSet<String>, f: impl FnOnce(&mut Self)) {
        self.scopes.push(names);
        f(self);
        self.scopes.pop();
    }

    /// A function's parameters and body, in a scope with its own bindings.
    fn function_body(&mut self, params: &mut [Param], body: &mut Statement) {
        let mut names: HashSet<String> = param_names(params).into_iter().collect();
        hoisted_names(body, &mut names);
        if let Statement::Block(block) = &*body {
            names.extend(lexical_names(&block.body));
        }
        names.insert("arguments".into());
        // Default values see the parameters, not imports of the same name.
        let mut bound: HashSet<String> = param_names(params).into_iter().collect();
        bound.insert("arguments".into());
        self.with_scope(bound, |r| r.params(params));
        self.with_scope(names, |r| match body {
            Statement::Block(block) => block.body.iter_mut().for_each(|s| r.statement(s)),
            other => r.statement(other),
        });
    }

    fn enter_function(&mut self, is_async: bool, plain: bool) {
        self.function_depth += 1;
        self.async_stack.push(is_async);
        self.plain_depth += usize::from(plain);
    }

    fn leave_function(&mut self, plain: bool) {
        self.function_depth -= 1;
        self.async_stack.pop();
        self.plain_depth -= usize::from(plain);
    }

    fn syntax_error(&mut self, message: &str) {
        self.error.get_or_insert_with(|| message.to_string());
    }

    fn await_allowed(&self) -> bool {
        self.async_stack.last().copied().unwrap_or(true)
    }

    fn function(&mut self, f: &mut FunctionExprData) {
        let mut own = HashSet::default();
        if let (Some(name), false) = (&f.name, f.inferred_name) {
            own.insert(name.clone());
        }
        self.enter_function(f.is_async, true);
        self.with_scope(own, |r| {
            let mut params = std::mem::take(&mut f.params);
            r.function_body(&mut params, std::rc::Rc::make_mut(&mut f.body));
            f.params = params;
        });
        self.leave_function(true);
    }

    fn params(&mut self, params: &mut [Param]) {
        for param in params {
            match param {
                Param::Default(_, e) => self.expression(e),
                Param::ObjectPatternDefault(p, e) => {
                    self.object_pattern(p);
                    self.expression(e);
                }
                Param::ArrayPatternDefault(p, e) => {
                    self.array_pattern(p);
                    self.expression(e);
                }
                Param::ObjectPattern(p) => self.object_pattern(p),
                Param::ArrayPattern(p) => self.array_pattern(p),
                Param::RestPattern(b) => self.binding(b),
                Param::Ident(_) | Param::Rest(_) => {}
            }
        }
    }

    fn binding(&mut self, binding: &mut Binding) {
        match binding {
            Binding::Ident(_) => {}
            Binding::ObjectPattern(p) => self.object_pattern(p),
            Binding::ArrayPattern(p) => self.array_pattern(p),
            Binding::Target(e) => self.expression(e),
        }
    }

    fn object_pattern(&mut self, props: &mut [ObjectPatternProp]) {
        for prop in props {
            match &mut prop.target {
                ObjectPatternTarget::Expr(e) => self.expression(e),
                ObjectPatternTarget::Pattern(b) => self.binding(b),
                ObjectPatternTarget::Ident(_) => {}
            }
            if let Some(d) = &mut prop.default_init {
                self.expression(d);
            }
        }
    }

    fn array_pattern(&mut self, elems: &mut [ArrayPatternElem]) {
        for elem in elems {
            if let Some(b) = &mut elem.binding {
                self.binding(b);
            }
            if let Some(d) = &mut elem.default_init {
                self.expression(d);
            }
        }
    }

    fn declarators(&mut self, declarations: &mut [VarDeclarator]) {
        for d in declarations {
            self.binding(&mut d.binding);
            if let Some(init) = &mut d.init {
                self.expression(init);
            }
        }
    }

    fn statements_in_block(&mut self, statements: &mut [Statement]) {
        let names = lexical_names(statements);
        self.with_scope(names, |r| statements.iter_mut().for_each(|s| r.statement(s)));
    }

    fn statement(&mut self, statement: &mut Statement) {
        match statement {
            // The parser keeps the bodies of a module, whose names change here.
            Statement::Later(_) => {}
            Statement::Block(b) => self.statements_in_block(&mut b.body),
            Statement::Labeled(l) => self.statement(&mut l.body),
            Statement::If(i) => {
                self.expression(&mut i.condition);
                self.statement(&mut i.then_branch);
                if let Some(e) = &mut i.else_branch {
                    self.statement(e);
                }
            }
            Statement::With(w) => {
                self.expression(&mut w.object);
                self.statement(&mut w.body);
            }
            Statement::While(w) => {
                self.expression(&mut w.condition);
                self.statement(&mut w.body);
            }
            Statement::DoWhile(d) => {
                self.statement(&mut d.body);
                self.expression(&mut d.condition);
            }
            Statement::For(f) => {
                let mut names = HashSet::default();
                if let Some(init) = &f.init
                    && matches!(**init, Statement::LetDecl(_) | Statement::ConstDecl(_))
                {
                    names.extend(declared_names(init));
                }
                self.with_scope(names, |r| {
                    if let Some(init) = &mut f.init {
                        r.statement(init);
                    }
                    if let Some(c) = &mut f.condition {
                        r.expression(c);
                    }
                    if let Some(u) = &mut f.update {
                        r.expression(u);
                    }
                    r.statement(&mut f.body);
                });
            }
            Statement::ForIn(f) => {
                let names = self.for_left(&mut f.left);
                self.with_scope(names, |r| {
                    r.expression(&mut f.right);
                    r.statement(&mut f.body);
                });
            }
            Statement::ForOf(f) => {
                if f.is_await && self.function_depth == 0 {
                    self.top_level_await = true;
                } else if f.is_await && !self.await_allowed() {
                    self.syntax_error("for await is only valid in async functions and at the top level of modules");
                }
                let names = self.for_left(&mut f.left);
                self.with_scope(names, |r| {
                    r.expression(&mut f.right);
                    r.statement(&mut f.body);
                });
            }
            Statement::Return(r) => {
                if let Some(a) = &mut r.argument {
                    self.expression(a);
                }
            }
            Statement::Break(_) | Statement::Continue(_) | Statement::Empty(_) => {}
            Statement::Expression(e) => self.expression(&mut e.expression),
            Statement::VarDecl(d) => self.declarators(&mut d.declarations),
            Statement::LetDecl(d) => self.declarators(&mut d.declarations),
            Statement::ConstDecl(d) => self.declarators(&mut d.declarations),
            Statement::FunctionDecl(f) => {
                self.enter_function(f.is_async, true);
                let mut params = std::mem::take(&mut f.params);
                self.function_body(&mut params, std::rc::Rc::make_mut(&mut f.body));
                f.params = params;
                self.leave_function(true);
            }
            Statement::ClassDecl(c) => {
                if let Some(s) = &mut c.superclass {
                    self.expression(s);
                }
                let names = HashSet::from_iter([c.name.clone()]);
                self.with_scope(names, |r| r.class_body(&mut c.body));
            }
            Statement::Throw(t) => self.expression(&mut t.argument),
            Statement::Try(t) => {
                self.statement(&mut t.body);
                if let Some(c) = &mut t.catch_body {
                    let names: HashSet<String> = t.catch_param.iter().cloned().collect();
                    self.with_scope(names, |r| r.statement(c));
                }
                if let Some(f) = &mut t.finally_body {
                    self.statement(f);
                }
            }
            Statement::Switch(s) => {
                self.expression(&mut s.discriminant);
                let all: Vec<Statement> = s.cases.iter().flat_map(|c| c.body.iter().cloned()).collect();
                let names = lexical_names(&all);
                self.with_scope(names, |r| {
                    for case in &mut s.cases {
                        if let Some(t) = &mut case.test {
                            r.expression(t);
                        }
                        case.body.iter_mut().for_each(|s| r.statement(s));
                    }
                });
            }
        }
    }

    fn for_left(&mut self, left: &mut ForInOfLeft) -> HashSet<String> {
        match left {
            ForInOfLeft::LetDecl(n) | ForInOfLeft::ConstDecl(n) => HashSet::from_iter([n.clone()]),
            ForInOfLeft::LetBinding(b) | ForInOfLeft::ConstBinding(b) => {
                self.binding(b);
                b.names().into_iter().map(str::to_string).collect()
            }
            ForInOfLeft::VarBinding(b) | ForInOfLeft::Pattern(b) => {
                self.binding(b);
                HashSet::default()
            }
            // An assignment target that is an import stays as written: it
            // writes the binding, which is read-only.
            ForInOfLeft::VarDecl(_) | ForInOfLeft::Identifier(_) => HashSet::default(),
        }
    }

    fn class_body(&mut self, body: &mut ClassBody) {
        for member in &mut body.members {
            if let ClassMemberKey::Computed(e) = &mut member.key {
                self.expression(e);
            }
            match &mut member.kind {
                ClassMemberKind::Method(f) | ClassMemberKind::Get(f) | ClassMemberKind::Set(f) => self.function(f),
                ClassMemberKind::Field(Some(init)) => {
                    self.enter_function(false, true);
                    self.expression(init);
                    self.leave_function(true);
                }
                ClassMemberKind::Field(None) => {}
            }
        }
    }

    fn args(&mut self, args: &mut [CallArg]) {
        for arg in args {
            match arg {
                CallArg::Expr(e) | CallArg::Spread(e) => self.expression(e),
            }
        }
    }

    fn expression(&mut self, expression: &mut Expression) {
        match expression {
            Expression::Identifier(identifier) => {
                if let Some(replacement) = self.replacement(&identifier.name, identifier.span) {
                    *expression = replacement;
                }
            }
            Expression::NewTarget(_) => {
                if self.plain_depth == 0 {
                    self.syntax_error("new.target is only valid in functions");
                }
            }
            Expression::Literal(_) | Expression::This(_) | Expression::Target(_) | Expression::Super(_) => {}
            Expression::Binary(b) => {
                self.expression(&mut b.left);
                self.expression(&mut b.right);
            }
            Expression::Unary(u) => self.expression(&mut u.argument),
            Expression::Call(c) => {
                self.expression(&mut c.callee);
                self.args(&mut c.args);
            }
            Expression::New(n) => {
                self.expression(&mut n.callee);
                self.args(&mut n.args);
            }
            Expression::Assign(a) => {
                self.target(&mut a.left);
                self.expression(&mut a.right);
            }
            Expression::LogicalAssign(a) => {
                self.target(&mut a.left);
                self.expression(&mut a.right);
            }
            Expression::Conditional(c) => {
                self.expression(&mut c.condition);
                self.expression(&mut c.then_expr);
                self.expression(&mut c.else_expr);
            }
            Expression::ObjectLiteral(o) => {
                for property in &mut o.properties {
                    match property {
                        ObjectPropertyOrSpread::Spread(e) => self.expression(e),
                        ObjectPropertyOrSpread::Property(p) => {
                            if let ObjectPropertyKey::Computed(k) = &mut p.key {
                                self.expression(k);
                            }
                            self.expression(&mut p.value);
                        }
                    }
                }
            }
            Expression::ArrayLiteral(a) => {
                for element in &mut a.elements {
                    match element {
                        ArrayElement::Expr(e) | ArrayElement::Spread(e) => self.expression(e),
                        ArrayElement::Hole => {}
                    }
                }
            }
            Expression::Member(m) => {
                self.expression(&mut m.object);
                if let MemberProperty::Expression(e) = &mut m.property {
                    self.expression(e);
                }
            }
            Expression::FunctionExpr(f) => self.function(f),
            Expression::ArrowFunction(a) => {
                self.enter_function(a.is_async, false);
                let names: HashSet<String> = param_names(&a.params).into_iter().collect();
                self.with_scope(names, |r| {
                    let mut params = std::mem::take(&mut a.params);
                    r.params(&mut params);
                    a.params = params;
                    match &mut a.body {
                        ArrowBody::Expression(e) => r.expression(e),
                        ArrowBody::Block(b) => {
                            let mut hoisted = HashSet::default();
                            hoisted_names(b, &mut hoisted);
                            r.with_scope(hoisted, |r| r.statement(std::rc::Rc::make_mut(b)));
                        }
                    }
                });
                self.leave_function(false);
            }
            Expression::PrefixIncrement(p)
            | Expression::PrefixDecrement(p)
            | Expression::PostfixIncrement(p)
            | Expression::PostfixDecrement(p) => self.target(&mut p.argument),
            Expression::ClassExpr(c) => {
                if let Some(s) = &mut c.superclass {
                    self.expression(s);
                }
                let names: HashSet<String> = c.name.iter().cloned().collect();
                self.with_scope(names, |r| r.class_body(&mut c.body));
            }
            Expression::Yield(y) => {
                if let Some(a) = &mut y.argument {
                    self.expression(a);
                }
            }
            Expression::Await(a) => {
                if self.function_depth == 0 {
                    self.top_level_await = true;
                } else if !self.await_allowed() {
                    self.syntax_error("await is only valid in async functions and at the top level of modules");
                }
                self.expression(&mut a.argument);
            }
        }
    }
}

/// Defines the helpers module code calls, once per realm.
pub const HELPERS: &str = include_str!("module_runtime.js");

/// One module of a graph to run: its URL, source and how each of its
/// specifiers resolved.
#[derive(Clone)]
pub struct ModuleSource {
    pub url: String,
    pub source: String,
    pub resolved: HashMap<String, String>,
}

/// A module of the graph being linked.
pub struct Planned<'a> {
    pub module: std::borrow::Cow<'a, ModuleSource>,
    pub requests: Vec<String>,
    /// The module each request stands for, by identity (see `module_graph::identity`).
    pub dependencies: Vec<String>,
    /// The requests in evaluation order: the dependency's identity and whether it is deferred.
    pub order: Vec<(String, bool)>,
    pub is_async: bool,
    /// Namespace entries: export name, defining module, local binding (`None` for a namespace).
    pub namespace: Vec<(String, String, Option<String>, bool)>,
}

/// The linking script for `order` (dependencies first), with
/// `__liora_module_fn_N` placeholders for the wrapped modules.
pub fn graph_script(order: &[Planned]) -> String {
    let mut text = String::from("(function () {\nvar M = __liora_modules;\n");
    for (i, planned) in order.iter().enumerate() {
        let module = &planned.module;
        text.push_str(&format!("var n{i} = __liora_declare({});\n", js_string(&module.url)));
        let resolve: Vec<String> = module.resolved.iter().map(|(spec, url)| format!("{}: {}", js_string(spec), js_string(url))).collect();
        text.push_str(&format!("var meta{i} = __liora_make_meta({}, {{ {} }});\n", js_string(&module.url), resolve.join(", ")));
    }
    for (i, planned) in order.iter().enumerate() {
        let deps: Vec<String> = planned
            .dependencies
            .iter()
            .map(|url| format!("M[{}]", js_string(url)))
            .collect();
        let mut args = vec![format!("n{i}")];
        args.extend(deps);
        args.push(format!("meta{i}"));
        text.push_str(&format!("var g{i} = __liora_module_fn_{i}.call(undefined, {});\nvar f{i} = g{i}.next();\n", args.join(", ")));
    }
    for (i, planned) in order.iter().enumerate() {
        let entries: Vec<String> = planned
            .namespace
            .iter()
            .map(|(name, module, local, deferred)| {
                format!("[{}, {}, {}, {deferred}]", js_string(name), js_string(module), local.as_deref().map_or("null".to_string(), js_string))
            })
            .collect();
        text.push_str(&format!("__liora_seal(n{i}, [{}]);\n", entries.join(", ")));
    }
    for (i, planned) in order.iter().enumerate() {
        let requested: Vec<String> = planned.dependencies.iter().map(|url| js_string(url)).collect();
        let deferred: Vec<String> = planned.order.iter().map(|(url, d)| format!("[{}, {d}]", js_string(url))).collect();
        text.push_str(&format!(
            "__liora_record({}, g{i}, {}, [{}], f{i}, [{}]);\n",
            js_string(&planned.module.url),
            planned.is_async,
            requested.join(", "),
            deferred.join(", ")
        ));
    }
    text.push_str("})();\n");
    text
}

/// Replaces each `__liora_module_fn_N` identifier in `statements` with the
/// matching function expression.
pub fn splice(statements: &mut [Statement], functions: &mut Vec<Option<FunctionExprData>>) {
    struct Splicer<'a> {
        functions: &'a mut Vec<Option<FunctionExprData>>,
    }
    impl Splicer<'_> {
        fn statement(&mut self, s: &mut Statement) {
            match s {
                Statement::Block(b) => b.body.iter_mut().for_each(|s| self.statement(s)),
                Statement::Expression(e) => self.expression(&mut e.expression),
                Statement::VarDecl(d) => {
                    for declarator in &mut d.declarations {
                        if let Some(init) = &mut declarator.init {
                            self.expression(init);
                        }
                    }
                }
                Statement::Return(r) => {
                    if let Some(a) = &mut r.argument {
                        self.expression(a);
                    }
                }
                Statement::FunctionDecl(f) => self.statement(std::rc::Rc::make_mut(&mut f.body)),
                _ => {}
            }
        }
        fn expression(&mut self, e: &mut Expression) {
            match e {
                Expression::Identifier(identifier) => {
                    if let Some(index) = identifier.name.strip_prefix("__liora_module_fn_").and_then(|n| n.parse::<usize>().ok())
                        && let Some(function) = self.functions.get_mut(index).and_then(Option::take)
                    {
                        *e = Expression::FunctionExpr(function);
                    }
                }
                Expression::Call(c) => {
                    self.expression(&mut c.callee);
                    for arg in &mut c.args {
                        match arg {
                            CallArg::Expr(e) | CallArg::Spread(e) => self.expression(e),
                        }
                    }
                }
                Expression::FunctionExpr(f) => self.statement(std::rc::Rc::make_mut(&mut f.body)),
                Expression::Member(m) => self.expression(&mut m.object),
                Expression::Assign(a) => self.expression(&mut a.right),
                _ => {}
            }
        }
    }
    let mut splicer = Splicer { functions };
    statements.iter_mut().for_each(|s| splicer.statement(s));
}
