use crate::diagnostics::Span;
use crate::frontend::ast::*;
use crate::ir::annex_b;
use crate::ir::bindings::{CONSTANT, FIXED, Flags, UNREADY};
use crate::ir::hir::*;
use crate::runtime::builtins;
use crate::fast_hash::{HashMap, HashSet};
use std::rc::Rc;

fn b(category: &str, name: &str) -> u16 {
    builtins::resolve(category, name).map(|id| id as u16).unwrap_or_else(|| panic!("builtin {}::{}", category, name))
}

const GLOBAL_NAMES: &[&str] = &[
    "Object",
    "Array",
    "String",
    "Number",
    "Boolean",
    "Error",
    "Math",
    "JSON",
    "Date",
    "RegExp",
    "Map",
    "Set",
    "Symbol",
    "NaN",
    "Infinity",
    "$262",
    "console",
    "print",
    "__liora_meta",
    "__liora_template",
    "ReferenceError",
    "TypeError",
    "RangeError",
    "SyntaxError",
    "URIError",
    "EvalError",
    "AggregateError",
    "globalThis",
    "Int32Array",
    "Uint8Array",
    "Uint8ClampedArray",
    "ArrayBuffer",
    "Reflect",
    "WeakMap",
    "WeakSet",
    "DataView",
    "Int8Array",
    "Int16Array",
    "Uint16Array",
    "Uint32Array",
    "Float32Array",
    "Float64Array",
    "Float16Array",
    "BigInt64Array",
    "BigUint64Array",
    "eval",
    "encodeURI",
    "encodeURIComponent",
    "escape",
    "unescape",
    "decodeURI",
    "decodeURIComponent",
    "parseInt",
    "parseFloat",
    "isNaN",
    "isFinite",
    "Function",
    "Promise",
    "Temporal",
    "Proxy",
    "Intl",
];

#[derive(Debug)]
pub enum LowerError {
    Unsupported(String, Option<Span>),
}

impl std::fmt::Display for LowerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LowerError::Unsupported(msg, span) => {
                let loc = span.map(|s| format!(" at {}", s)).unwrap_or_default();
                write!(f, "unsupported: {}{}", msg, loc)
            }
        }
    }
}

impl std::error::Error for LowerError {}

/// A function found in the script. Function expressions are borrowed from the
/// AST; declarations, arrows and synthetic constructors are converted when compiled.
enum CollectedFn<'a> {
    Expr(&'a FunctionExprData),
    Decl(&'a FunctionDeclStmt),
    Arrow(&'a ArrowFunctionExpr),
    Owned(FunctionExprData),
    /// A class or object literal member that may use `super`.
    Member { super_name: String, is_static: bool, function: Box<CollectedFn<'a>> },
}

impl CollectedFn<'_> {
    fn to_fe(&self) -> std::borrow::Cow<'_, FunctionExprData> {
        use std::borrow::Cow;
        match self {
            CollectedFn::Expr(fe) => Cow::Borrowed(fe),
            CollectedFn::Owned(fe) => Cow::Borrowed(fe),
            CollectedFn::Member { function, .. } => function.to_fe(),
            CollectedFn::Decl(f) => Cow::Owned(FunctionExprData {
                class_ctor: false,
                id: f.id,
                source: f.source.clone(),
                span: f.span,
                name: Some(f.name.clone()),
                params: f.params.clone(),
                body: f.body.clone(),
                is_generator: f.is_generator,
                is_async: f.is_async,
                inferred_name: false,
                is_arrow: false,
                is_method: false,
                contains_arrow: f.contains_arrow,
                has_eval: f.has_eval,
            }),
            CollectedFn::Arrow(af) => Cow::Owned(FunctionExprData {
                class_ctor: false,
                id: af.id,
                source: af.source.clone(),
                span: af.span,
                name: af.name.clone(),
                params: af.params.clone(),
                body: af.body.clone().into_block(af.span),
                is_generator: false,
                is_async: af.is_async,
                inferred_name: true,
                is_arrow: true,
                is_method: false,
                contains_arrow: false,
                has_eval: af.has_eval,
            }),
        }
    }
}

fn collect_function_exprs<'a>(script: &'a Script) -> Vec<(NodeId, CollectedFn<'a>)> {
    let mut out = Vec::new();
    for stmt in &script.body {
        collect_function_exprs_stmt(stmt, &mut out);
    }
    out
}

fn collect_function_exprs_stmt<'a>(stmt: &'a Statement, out: &mut Vec<(NodeId, CollectedFn<'a>)>) {
    match stmt {
        Statement::Block(b) => {
            for s in &b.body {
                collect_function_exprs_stmt(s, out);
            }
        }
        Statement::Labeled(l) => collect_function_exprs_stmt(&l.body, out),
        Statement::FunctionDecl(f) => {
            out.push((f.id, CollectedFn::Decl(f)));
            collect_function_exprs_params(&f.params, out);
            collect_function_exprs_stmt(&f.body, out);
        }
        Statement::If(i) => {
            collect_function_exprs_expr(&i.condition, out);
            collect_function_exprs_stmt(&i.then_branch, out);
            if let Some(e) = &i.else_branch {
                collect_function_exprs_stmt(e, out);
            }
        }
        Statement::With(w) => {
            collect_function_exprs_expr(&w.object, out);
            collect_function_exprs_stmt(&w.body, out);
        }
        Statement::While(w) => {
            collect_function_exprs_expr(&w.condition, out);
            collect_function_exprs_stmt(&w.body, out);
        }
        Statement::DoWhile(d) => {
            collect_function_exprs_expr(&d.condition, out);
            collect_function_exprs_stmt(&d.body, out);
        }
        Statement::For(f) => {
            if let Some(i) = &f.init {
                collect_function_exprs_stmt(i, out);
            }
            if let Some(t) = &f.condition {
                collect_function_exprs_expr(t, out);
            }
            if let Some(u) = &f.update {
                collect_function_exprs_expr(u, out);
            }
            collect_function_exprs_stmt(&f.body, out);
        }
        Statement::ForIn(f) => {
            collect_function_exprs_for_in_of_left(&f.left, out);
            collect_function_exprs_expr(&f.right, out);
            collect_function_exprs_stmt(&f.body, out);
        }
        Statement::ForOf(f) => {
            collect_function_exprs_for_in_of_left(&f.left, out);
            collect_function_exprs_expr(&f.right, out);
            collect_function_exprs_stmt(&f.body, out);
        }
        Statement::Try(t) => {
            collect_function_exprs_stmt(&t.body, out);
            if let Some(c) = &t.catch_body {
                collect_function_exprs_stmt(c, out);
            }
            if let Some(f) = &t.finally_body {
                collect_function_exprs_stmt(f, out);
            }
        }
        Statement::Switch(s) => {
            collect_function_exprs_expr(&s.discriminant, out);
            for c in &s.cases {
                if let Some(t) = &c.test {
                    collect_function_exprs_expr(t, out);
                }
                for stmt in &c.body {
                    collect_function_exprs_stmt(stmt, out);
                }
            }
        }
        Statement::Return(r) => {
            if let Some(arg) = &r.argument {
                collect_function_exprs_expr(arg, out);
            }
        }
        Statement::Throw(t) => collect_function_exprs_expr(&t.argument, out),
        Statement::Expression(e) => collect_function_exprs_expr(&e.expression, out),
        Statement::Empty(_) => {}
        Statement::VarDecl(v) => {
            for d in &v.declarations {
                collect_function_exprs_binding(&d.binding, out);
                if let Some(init) = &d.init {
                    collect_function_exprs_expr(init, out);
                }
            }
        }
        Statement::LetDecl(v) => {
            for d in &v.declarations {
                collect_function_exprs_binding(&d.binding, out);
                if let Some(init) = &d.init {
                    collect_function_exprs_expr(init, out);
                }
            }
        }
        Statement::ConstDecl(v) => {
            for d in &v.declarations {
                collect_function_exprs_binding(&d.binding, out);
                if let Some(init) = &d.init {
                    collect_function_exprs_expr(init, out);
                }
            }
        }
        Statement::ClassDecl(c) => {
            collect_class_body_fes(c.id, Some(&c.name), &c.body, c.superclass.is_some(), c.span, out);
        }
        _ => {}
    }
}

fn collect_function_exprs_expr<'a>(expr: &'a Expression, out: &mut Vec<(NodeId, CollectedFn<'a>)>) {
    match expr {
        Expression::FunctionExpr(fe) => {
            out.push((fe.id, CollectedFn::Expr(fe)));
            collect_function_exprs_params(&fe.params, out);
            collect_function_exprs_stmt(&fe.body, out);
        }
        Expression::ArrowFunction(af) => {
            out.push((af.id, CollectedFn::Arrow(af)));
            collect_function_exprs_params(&af.params, out);
            match &af.body {
                ArrowBody::Block(s) => collect_function_exprs_stmt(s, out),
                ArrowBody::Expression(e) => collect_function_exprs_expr(e, out),
            }
        }
        Expression::Call(e) => {
            collect_function_exprs_expr(&e.callee, out);
            for a in &e.args {
                match a {
                    CallArg::Expr(expr) => collect_function_exprs_expr(expr, out),
                    CallArg::Spread(expr) => collect_function_exprs_expr(expr, out),
                }
            }
        }
        Expression::Member(m) => {
            collect_function_exprs_expr(&m.object, out);
            if let MemberProperty::Expression(k) = &m.property {
                collect_function_exprs_expr(k, out);
            }
        }
        Expression::Assign(e) => {
            collect_function_exprs_expr(&e.left, out);
            collect_function_exprs_expr(&e.right, out);
        }
        Expression::LogicalAssign(e) => {
            collect_function_exprs_expr(&e.left, out);
            collect_function_exprs_expr(&e.right, out);
        }
        Expression::Binary(b) => {
            collect_function_exprs_expr(&b.left, out);
            collect_function_exprs_expr(&b.right, out);
        }
        Expression::Unary(u) => collect_function_exprs_expr(&u.argument, out),
        Expression::PrefixIncrement(p)
        | Expression::PrefixDecrement(p)
        | Expression::PostfixIncrement(p)
        | Expression::PostfixDecrement(p) => {
            collect_function_exprs_expr(&p.argument, out);
        }
        Expression::New(n) => {
            collect_function_exprs_expr(&n.callee, out);
            for a in &n.args {
                match a {
                    CallArg::Expr(expr) => collect_function_exprs_expr(expr, out),
                    CallArg::Spread(expr) => collect_function_exprs_expr(expr, out),
                }
            }
        }
        Expression::Conditional(c) => {
            collect_function_exprs_expr(&c.condition, out);
            collect_function_exprs_expr(&c.then_expr, out);
            collect_function_exprs_expr(&c.else_expr, out);
        }
        Expression::ObjectLiteral(o) => {
            for prop in &o.properties {
                match prop {
                    ObjectPropertyOrSpread::Property(p) => {
                        if let ObjectPropertyKey::Computed(key_expr) = &p.key {
                            collect_function_exprs_expr(key_expr, out);
                        }
                        let method = out.len();
                        collect_function_exprs_expr(&p.value, out);
                        if uses_super(prop) {
                            let (id, function) = out.remove(method);
                            let member = CollectedFn::Member { super_name: home_object_name(o.id), is_static: false, function: Box::new(function) };
                            out.insert(method, (id, member));
                        }
                    }
                    ObjectPropertyOrSpread::Spread(expr) => {
                        collect_function_exprs_expr(expr, out);
                    }
                }
            }
        }
        Expression::ArrayLiteral(a) => {
            for e in &a.elements {
                match e {
                    ArrayElement::Expr(expr) => collect_function_exprs_expr(expr, out),
                    ArrayElement::Spread(expr) => collect_function_exprs_expr(expr, out),
                    ArrayElement::Hole => {}
                }
            }
        }
        Expression::ClassExpr(ce) => {
            collect_class_body_fes(ce.id, ce.name.as_deref(), &ce.body, ce.superclass.is_some(), ce.span, out);
        }
        _ => {}
    }
}

fn collect_class_body_fes<'a>(
    class_id: NodeId,
    class_name: Option<&str>,
    body: &'a ClassBody,
    has_superclass: bool,
    span: Span,
    out: &mut Vec<(NodeId, CollectedFn<'a>)>,
) {
    let in_class = |is_static: bool, function: CollectedFn<'a>| CollectedFn::Member {
        super_name: class_super_name(class_id, has_superclass),
        is_static,
        function: Box::new(function),
    };
    let has_explicit_ctor = body
        .members
        .iter()
        .any(|m| matches!(&m.key, ClassMemberKey::Ident(n) if n == "constructor") && !m.is_static);
    if !has_explicit_ctor {
        // Synthetic default constructor uses a deterministic NodeId derived from the class id.
        // Bit 30 is set to distinguish from real AST NodeIds (which are assigned sequentially).
        // make_default_ctor uses the same derivation so scan and compile produce matching IDs.
        let synthetic_ce = ClassExprData {
            id: class_id,
            span,
            name: None,
            inferred_name: false,
            superclass: if has_superclass {
                use crate::frontend::ast::{LiteralExpr, LiteralValue};
                Some(Box::new(Expression::Literal(LiteralExpr {
                    id: NodeId(0),
                    span,
                    value: LiteralValue::Null,
                    legacy_octal: false,
                })))
            } else {
                None
            },
            body: ClassBody {
                span,
                members: vec![],
                field_eval: false,
            },
        };
        let default_ctor = make_default_ctor(&synthetic_ce, span);
        let default_ctor = with_instance_fields(default_ctor, &ClassExprData { id: class_id, span, name: None, inferred_name: false, superclass: synthetic_ce.superclass.clone(), body: keyed_body(class_id, body) }, span);
        out.push((default_ctor.id, in_class(false, CollectedFn::Owned(default_ctor))));
    }
    // The constructor the pre-scan registers must be the one compile_class_expr
    // builds, with the instance field initializers already in its body.
    let fields_class = ClassExprData {
        id: class_id,
        span,
        name: None,
        inferred_name: false,
        superclass: if has_superclass {
            Some(Box::new(Expression::Literal(crate::frontend::ast::LiteralExpr {
                id: NodeId(0),
                span,
                value: crate::frontend::ast::LiteralValue::Null,
                legacy_octal: false,
            })))
        } else {
            None
        },
        body: keyed_body(class_id, body),
    };
    for member in &body.members {
        if let ClassMemberKind::Method(fe) = &member.kind
            && !member.is_static
            && matches!(&member.key, ClassMemberKey::Ident(n) if n == "constructor")
        {
            // It is the class: known by its name, not as `constructor`.
            let mut constructor = with_instance_fields(fe.clone(), &fields_class, span);
            constructor.name = Some(class_name.unwrap_or_default().to_string());
            constructor.inferred_name = true;
            out.push((fe.id, in_class(false, CollectedFn::Owned(constructor))));
            collect_function_exprs_params(&fe.params, out);
            collect_function_exprs_stmt(&fe.body, out);
            continue;
        }
        match &member.kind {
            ClassMemberKind::Method(fe) | ClassMemberKind::Get(fe) | ClassMemberKind::Set(fe) => {
                out.push((fe.id, in_class(member.is_static, CollectedFn::Expr(fe))));
                collect_function_exprs_params(&fe.params, out);
                collect_function_exprs_stmt(&fe.body, out);
            }
            ClassMemberKind::Field(Some(init_expr)) => {
                collect_function_exprs_expr(init_expr, out);
            }
            ClassMemberKind::Field(None) => {}
        }
    }
}

fn collect_function_exprs_binding<'a>(binding: &'a Binding, out: &mut Vec<(NodeId, CollectedFn<'a>)>) {
    match binding {
        Binding::Ident(_) => {}
        Binding::ObjectPattern(props) => collect_function_exprs_object_props(props, out),
        Binding::ArrayPattern(elems) => collect_function_exprs_array_elems(elems, out),
        Binding::Target(expr) => collect_function_exprs_expr(expr, out),
    }
}

fn collect_function_exprs_object_props<'a>(props: &'a [ObjectPatternProp], out: &mut Vec<(NodeId, CollectedFn<'a>)>) {
    for prop in props {
        if let Some(computed) = &prop.computed {
            collect_function_exprs_expr(computed, out);
        }
        if let Some(default_init) = &prop.default_init {
            collect_function_exprs_expr(default_init, out);
        }
        match &prop.target {
            ObjectPatternTarget::Ident(_) => {}
            ObjectPatternTarget::Expr(e) => collect_function_exprs_expr(e, out),
            ObjectPatternTarget::Pattern(b) => collect_function_exprs_binding(b, out),
        }
    }
}

fn collect_function_exprs_array_elems<'a>(elems: &'a [ArrayPatternElem], out: &mut Vec<(NodeId, CollectedFn<'a>)>) {
    for elem in elems {
        if let Some(default_init) = &elem.default_init {
            collect_function_exprs_expr(default_init, out);
        }
        if let Some(binding) = &elem.binding {
            collect_function_exprs_binding(binding, out);
        }
    }
}

/// Parameter defaults and destructuring defaults can hold function
/// expressions too; they are lowered with the function that owns them.
fn collect_function_exprs_params<'a>(params: &'a [Param], out: &mut Vec<(NodeId, CollectedFn<'a>)>) {
    for param in params {
        match param {
            Param::Ident(_) | Param::Rest(_) => {}
            Param::Default(_, e) => collect_function_exprs_expr(e, out),
            Param::RestPattern(b) => collect_function_exprs_binding(b, out),
            Param::ObjectPattern(props) => collect_function_exprs_object_props(props, out),
            Param::ArrayPattern(elems) => collect_function_exprs_array_elems(elems, out),
            Param::ObjectPatternDefault(props, e) => {
                collect_function_exprs_object_props(props, out);
                collect_function_exprs_expr(e, out);
            }
            Param::ArrayPatternDefault(elems, e) => {
                collect_function_exprs_array_elems(elems, out);
                collect_function_exprs_expr(e, out);
            }
        }
    }
}

fn collect_function_exprs_for_in_of_left<'a>(
    left: &'a ForInOfLeft,
    out: &mut Vec<(NodeId, CollectedFn<'a>)>,
) {
    match left {
        ForInOfLeft::VarBinding(binding)
        | ForInOfLeft::LetBinding(binding)
        | ForInOfLeft::ConstBinding(binding)
        | ForInOfLeft::Pattern(binding) => collect_function_exprs_binding(binding, out),
        ForInOfLeft::VarDecl(_)
        | ForInOfLeft::LetDecl(_)
        | ForInOfLeft::ConstDecl(_)
        | ForInOfLeft::Identifier(_) => {}
    }
}

fn is_use_strict_statement(statement: &Statement) -> bool {
    if let Statement::Expression(expression_statement) = statement
        && let Expression::Literal(literal_expr) = expression_statement.expression.as_ref()
        && let LiteralValue::String(strict_directive) = &literal_expr.value
    {
        return strict_directive == "use strict";
    }
    false
}

fn block_is_strict_body(body: &[Statement]) -> bool {
    body.iter()
        .take_while(|statement| matches!(statement, Statement::Expression(e) if matches!(e.expression.as_ref(), Expression::Literal(LiteralExpr { value: LiteralValue::String(_), .. }))))
        .any(is_use_strict_statement)
}

pub fn script_to_hir(script: &Script) -> Result<Vec<HirFunction>, LowerError> {
    Ok(script_to_hir_with_globals(script)?.0)
}

/// Lowers a script, also returning its top-level function declarations as
/// `(name, function index)`: the only functions bound to the global object.
pub fn script_to_hir_with_globals(
    script: &Script,
) -> Result<(Vec<HirFunction>, Vec<(String, usize)>), LowerError> {
    let mut top_level_globals: Vec<(String, usize)> = Vec::new();
    let script_is_strict = block_is_strict_body(&script.body);
    let mut func_index: HashMap<String, u32> = HashMap::default();
    let mut func_decls: Vec<&FunctionDeclStmt> = Vec::new();
    let mut top_level_init_stmts: Vec<&Statement> = Vec::new();
    for stmt in &script.body {
        match stmt {
            Statement::FunctionDecl(f) => {
                let idx = func_index.len() as u32;
                func_index.insert(f.name.clone(), idx);
                func_decls.push(f);
            }
            Statement::Empty(_)
            | Statement::Later(_)
            | Statement::Expression(_)
            | Statement::VarDecl(_)
            | Statement::LetDecl(_)
            | Statement::ConstDecl(_)
            | Statement::Block(_)
            | Statement::Labeled(_)
            | Statement::If(_)
            | Statement::With(_)
            | Statement::While(_)
            | Statement::DoWhile(_)
            | Statement::For(_)
            | Statement::ForIn(_)
            | Statement::ForOf(_)
            | Statement::Switch(_)
            | Statement::Try(_)
            | Statement::Throw(_)
            | Statement::Break(_)
            | Statement::Continue(_)
            | Statement::Return(_) => top_level_init_stmts.push(stmt),
            Statement::ClassDecl(_) => top_level_init_stmts.push(stmt),
        }
    }
    // Collect FEs only from the top-level init statements (not from function declaration bodies).
    // FEs inside function declarations are compiled inline during their parent compilation.
    let init_func_exprs: Vec<(NodeId, CollectedFn<'_>)> = if !top_level_init_stmts.is_empty() {
        let mut out = Vec::new();
        for s in &top_level_init_stmts {
            collect_function_exprs_stmt(s, &mut out);
        }
        out
    } else {
        Vec::new()
    };
    // A function inside another function expression is compiled inline with
    // its outer function (so it captures the outer bindings); only the others
    // get entries of their own.
    let init_func_exprs: Vec<(NodeId, CollectedFn<'_>)> = {
        let mut nested_ids: HashSet<NodeId> = HashSet::default();
        for (_, collected) in &init_func_exprs {
            let fe = collected.to_fe();
            let mut inner = Vec::new();
            collect_function_exprs_params(&fe.params, &mut inner);
            collect_function_exprs_stmt(&fe.body, &mut inner);
            nested_ids.extend(inner.into_iter().map(|(id, _)| id));
        }
        init_func_exprs.into_iter().filter(|(id, _)| !nested_ids.contains(id)).collect()
    };
    let _num_declared = func_decls.len() as u32;
    let n_init_fes = init_func_exprs.len() as u32;
    // Layout:
    //   [0]                       = __init__  (when top_level_init_stmts exist)
    //   [1 .. 1+n_init_fes]       = FEs from __init__, compiled separately
    //   [1+n_init_fes ..]         = per func_decl: [inline nested funcs, func_decl itself]
    // func_index_init maps decl names to their eventual indices (after __init__ + init FEs).
    let has_init = !top_level_init_stmts.is_empty();
    let decl_offset = if has_init { 1 + n_init_fes } else { 0 };
    let mut func_expr_map: HashMap<NodeId, u32> = HashMap::default();
    if has_init {
        for (i, (nid, _)) in init_func_exprs.iter().enumerate() {
            func_expr_map.insert(*nid, 1 + i as u32);
        }
    }
    let mut functions: Vec<HirFunction> = Vec::new();
    if has_init {
        let init_span = top_level_init_stmts
            .first()
            .map(|s| s.span())
            .unwrap_or_else(|| Span::point(crate::diagnostics::Position::start()));
        let init_body = BlockStmt {
            id: NodeId(0),
            span: init_span,
            body: top_level_init_stmts.iter().map(|s| (*s).clone()).collect(),
        };
        // Decl names shifted by decl_offset in init context.
        let func_index_init: HashMap<String, u32> = func_index
            .iter()
            .map(|(k, v)| (k.clone(), v + decl_offset))
            .collect();
        // __init__ uses functions: None — FEs resolve via func_expr_map.
        let (init_hir, _unused) = compile_init_block(
            &init_body,
            &func_index_init,
            &func_expr_map,
            decl_offset,
            script_is_strict,
        )?;
        functions.push(init_hir);
        // Placeholders for the init function expressions at 1..1+n_init_fes; they are
        // compiled once the declarations (and so the indices after them) are laid out.
        for _ in &init_func_exprs {
            functions.push(hir_placeholder());
        }
    }
    // func_index_comp for function declarations (each at decl_offset + original_idx).
    let func_index_comp: HashMap<String, u32> = func_index
        .iter()
        .map(|(k, v)| (k.clone(), v + decl_offset))
        .collect();
    // Empty map suffices for func_expr_map_comp since FEs in func decls compile inline.
    let func_expr_map_comp: HashMap<NodeId, u32> = HashMap::default();
    for f in func_decls {
        // Pre-allocate a slot for `f` so it gets a stable index that inner FEs can
        // reference (inner FEs are pushed at `base + 1`, `base + 2`, etc.).
        let base = functions.len() as u32;
        top_level_globals.push((f.name.clone(), base as usize));
        functions.push(hir_placeholder());
        let mut nested_funcs = Vec::new();
        let hir = compile_function(
            f,
            base,
            false,
            &func_index_comp,
            &func_expr_map_comp,
            Some(&mut nested_funcs),
            base + 1,
            None,
            None,
            script_is_strict,
        )?;
        functions.extend(nested_funcs);
        functions[base as usize] = hir;
    }

    // The init function expressions, compiled with their nested functions
    // inline and appended after the declarations.
    if has_init {
        for (index, (_, collected)) in init_func_exprs.iter().enumerate() {
            let fe = collected.to_fe();
            let base = functions.len() as u32;
            let mut nested = Vec::new();
            let hir = compile_function_expr_to_hir(
                &fe,
                &func_index_comp,
                &func_expr_map,
                Some(&mut nested),
                base,
                None,
                None,
                script_is_strict,
                Some(1 + index as u32),
                matches!(collected, CollectedFn::Member { is_static: true, .. }),
                match collected {
                    CollectedFn::Member { super_name, .. } => Some(super_name.clone()),
                    _ => None,
                },
            )?;
            functions.extend(nested);
            functions[1 + index] = hir;
        }
    }

    // With the new pre-allocated ordering, top-level function declarations land
    // exactly at their func_index_comp positions, so no remap is needed.

    Ok((functions, top_level_globals))
}

fn compile_init_block(
    block: &BlockStmt,
    func_index: &HashMap<String, u32>,
    func_expr_map: &HashMap<NodeId, u32>,
    functions_base: u32,
    strict: bool,
) -> Result<(HirFunction, Vec<HirFunction>), LowerError> {
    let span = block.span;
    let mut ctx = LowerCtx {
        blocks: vec![HirBlock {
            id: 0,
            ops: Vec::new(),
            terminator: HirTerminator::Return { span },
        }],
        current_block: 0,
        locals: Locals::default(),
        function_body: false,
        iteration_bindings: None,
        async_generator: false,
        static_home: false,
        next_static_home: false,
        next_is_arrow: false,
        field_inits: None,
        is_arrow: false,
        chain_spine: None,
        target: None,
        chain_end_now: None,
        with_object_slots: Vec::new(),
        publishes_classes: true,
        self_name: None,
        next_slot: 0,
        return_span: span,
        func_index,
        block_func_index: None,
        func_expr_map,
        functions: None,
        functions_base,
        loop_stack: Vec::new(),
        switch_break_stack: Vec::new(),
        construct_exits: Vec::new(),
        finally_frames: Vec::new(),
        exception_regions: Vec::new(),
        current_loop_label: None,
        label_map: HashMap::default(),
        label_alias: HashMap::default(),
        update_old: None,
        allow_function_captures: false,
        captured_names: Vec::new(),
        outer_binding_names: OuterNames::default(),
        with_binding_names: Vec::new(),
        inherited_with_slot_count: 0,
        strict,
        super_name: SUPER_NAME.to_string(),
        scalars: HashMap::default(),
        needs_init: HashSet::default(),
        head_names: Vec::new(),
        pinned: HashSet::default(),
        pending_params: Vec::new(),
        all_params: Vec::new(),
        arguments_parameter: false,
        derived_ctor: false,
        derived_exits: Vec::new(),
        derived_value: None,
        completion: None,
        typeof_probe: false,
        eval_wrapper: false,
        mapped_params: Vec::new(),
        in_field_value: false,
        body_lexical: Vec::new(),
        block_functions: false,
        in_block: false,
        annex_b: HashSet::default(),
        plain_block: false,
        wrapped_switch: None,
        global_code: false,
    };
    for s in &block.body {
        let _ = compile_statement(s, &mut ctx)?;
    }
    ctx.blocks[ctx.current_block].terminator = HirTerminator::Return { span };
    settle_declarations(&mut ctx.blocks, &ctx.needs_init);
    let init_hir = HirFunction {
        name: Some("__init__".to_string()),
        params: Vec::new(),
        is_strict: strict,
        source_span: None,
        source_text: None,
        has_simple_parameter_list: true,
        num_locals: ctx.next_slot,
        named_locals: named_locals_from_map(&ctx.locals.slots),
        captured_names: Vec::new(),
        rest_param_index: None,
        entry_block: 0,
        blocks: ctx.blocks,
        exception_regions: ctx.exception_regions,
        is_generator: false,
        is_async: false,
        length: 0,
        no_construct: false,
        derived_constructor: false,
        class_constructor: false,
        given_name: None,
        sealed: None,
        calls_by_index: false,
    };
    Ok((init_hir, Vec::new()))
}

/// A function's local slots by name, seen through its block scopes.
///
/// A binding declared in a nested block (`let`, `const`, `class`, a catch
/// parameter) gets a name of its own, `name@N`, so it shadows the outer
/// binding only inside the block, and closures, which find captured
/// variables by name, reach the right one. Inner functions inherit the
/// renamed bindings visible where they are made.
#[derive(Default)]
struct Locals {
    slots: HashMap<String, u32>,
    /// Innermost last: source name to the slot name it means there.
    scopes: Vec<HashMap<String, String>>,
    /// The bindings as inner functions see them, kept current by `refresh`.
    visible: VisibleSnapshot,
    /// Slot names of `let`, `const` and `class` bindings: a `var` of direct eval code may not go over them.
    lexical: HashSet<String>,
}

/// The bindings a nested function sees from one function: their names
/// (aliases' source names included) and the renamed block bindings among them.
#[derive(Clone, Default)]
struct VisibleSnapshot {
    names: Rc<HashSet<String>>,
    aliases: Rc<HashMap<String, String>>,
    flags: Flags,
}

/// The names visible to an inner function: one link per enclosing function
/// that has any, shared by every function nested below it, so making an inner
/// function costs O(1) instead of a copy of the enclosing names.
#[derive(Clone, Default)]
struct OuterNames {
    link: Option<Rc<OuterLink>>,
}

struct OuterLink {
    names: Rc<HashSet<String>>,
    /// Source name to slot name, over this link and all its parents (innermost wins).
    aliases: Rc<HashMap<String, String>>,
    flags: Flags,
    parent: Option<Rc<OuterLink>>,
}

impl OuterNames {
    fn contains(&self, name: &str) -> bool {
        let mut current = self.link.as_deref();
        while let Some(link) = current {
            if link.names.contains(name) {
                return true;
            }
            current = link.parent.as_deref();
        }
        false
    }

    fn aliases(&self) -> Rc<HashMap<String, String>> {
        self.link.as_ref().map(|link| link.aliases.clone()).unwrap_or_default()
    }

    fn all(&self) -> Vec<String> {
        let mut names = Vec::new();
        let mut current = self.link.as_deref();
        while let Some(link) = current {
            names.extend(link.names.iter().cloned());
            current = link.parent.as_deref();
        }
        names
    }

    /// The flags of the slot named `name` in the innermost function that has it.
    fn flags_of(&self, name: &str) -> u8 {
        let mut current = self.link.as_deref();
        while let Some(link) = current {
            if link.names.contains(name) {
                return link.flags.bits(name);
            }
            current = link.parent.as_deref();
        }
        0
    }

    /// These names plus `snapshot`'s, the innermost bindings taking precedence.
    fn extended(&self, snapshot: VisibleSnapshot) -> OuterNames {
        if snapshot.names.is_empty() {
            return self.clone();
        }
        let aliases = if snapshot.aliases.is_empty() {
            self.aliases()
        } else {
            let mut merged = (*self.aliases()).clone();
            merged.extend(snapshot.aliases.iter().map(|(source, slot)| (source.clone(), slot.clone())));
            Rc::new(merged)
        };
        OuterNames {
            link: Some(Rc::new(OuterLink {
                names: snapshot.names,
                aliases,
                flags: snapshot.flags,
                parent: self.link.clone(),
            })),
        }
    }
}

static NEXT_SCOPED_NAME: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

impl Locals {
    /// The slot name `name` refers to here.
    fn resolve<'n>(&'n self, name: &'n str) -> &'n str {
        for scope in self.scopes.iter().rev() {
            if let Some(scoped) = scope.get(name) {
                return scoped;
            }
        }
        name
    }

    fn get(&self, name: &str) -> Option<&u32> {
        self.slots.get(self.resolve(name))
    }

    fn contains_key(&self, name: &str) -> bool {
        self.slots.contains_key(self.resolve(name))
    }

    fn insert(&mut self, name: String, slot: u32) -> Option<u32> {
        let key = self.resolve(&name).to_string();
        let old = self.slots.insert(key, slot);
        if old.is_none() {
            self.refresh(&name);
        }
        old
    }

    /// The slot of `name`, or the next free one.
    fn slot_or_next(&mut self, name: &str, next_slot: &mut u32) -> u32 {
        if let Some(&slot) = self.get(name) {
            return slot;
        }
        let slot = *next_slot;
        *next_slot += 1;
        self.insert(name.to_string(), slot);
        slot
    }

    /// Updates `visible` after `slots` or `scopes` changed for `name`. In place unless
    /// an inner function still holds the snapshot.
    fn refresh(&mut self, name: &str) {
        let source = name.split('@').next().unwrap_or(name);
        let visible = self.resolve(source);
        let visible = self.slots.contains_key(visible).then(|| visible.to_string());
        let old = self.visible.aliases.get(source).map_or(source, String::as_str);
        let was_visible = self.visible.names.contains(old);
        if visible.as_deref() == was_visible.then_some(old) {
            return;
        }
        let old = old.to_string();
        let names = Rc::make_mut(&mut self.visible.names);
        names.remove(&old);
        names.remove(source);
        let Some(visible) = visible else {
            if old != source {
                Rc::make_mut(&mut self.visible.aliases).remove(source);
            }
            return;
        };
        names.insert(source.to_string());
        if visible != source {
            names.insert(visible.clone());
            Rc::make_mut(&mut self.visible.aliases).insert(source.to_string(), visible);
        } else if old != source {
            Rc::make_mut(&mut self.visible.aliases).remove(source);
        }
    }

    /// The slot name `name` means, when it may be read before its declaration ran.
    fn is_unready(&self, name: &str) -> bool {
        self.visible.flags.is_unready(self.resolve(name))
    }

    fn is_constant(&self, name: &str) -> bool {
        self.visible.flags.is_constant(self.resolve(name))
    }

    fn is_fixed(&self, name: &str) -> bool {
        self.visible.flags.is_fixed(self.resolve(name))
    }

    fn flag(&mut self, slot_name: &str, bits: u8) {
        self.visible.flags.set(slot_name, bits);
    }

    fn mark_ready(&mut self, name: &str) {
        let slot_name = self.resolve(name).to_string();
        self.visible.flags.clear_unready(&slot_name);
    }

    fn push_scope(&mut self) {
        // An empty scope changes no name's meaning.
        self.scopes.push(HashMap::default());
    }

    fn pop_scope(&mut self) {
        for name in self.scopes.pop().unwrap_or_default().into_keys() {
            self.refresh(&name);
        }
    }

    /// Declares `name` in the innermost scope with a new slot.
    fn declare_scoped(&mut self, name: &str, next_slot: &mut u32) -> u32 {
        let serial = NEXT_SCOPED_NAME.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let scoped = format!("{name}@{serial}");
        let slot = *next_slot;
        *next_slot += 1;
        self.slots.insert(scoped.clone(), slot);
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.to_string(), scoped);
        }
        self.refresh(name);
        slot
    }

    /// Binds `name` under its own name in the innermost scope (captures by name
    /// from a separately compiled function see this binding).
    fn bind_plain(&mut self, name: &str, slot: u32) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.to_string(), name.to_string());
        }
        self.slots.insert(name.to_string(), slot);
        self.refresh(name);
    }

    /// Binds `name` in the innermost scope to an existing slot.
    fn bind_scoped(&mut self, name: &str, slot: u32) {
        let serial = NEXT_SCOPED_NAME.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let scoped = format!("{name}@{serial}");
        self.slots.insert(scoped.clone(), slot);
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.to_string(), scoped);
        }
        self.refresh(name);
    }
}

impl std::ops::Index<&str> for Locals {
    type Output = u32;
    fn index(&self, name: &str) -> &u32 {
        &self.slots[self.resolve(name)]
    }
}

impl std::ops::Index<&String> for Locals {
    type Output = u32;
    fn index(&self, name: &String) -> &u32 {
        &self[name.as_str()]
    }
}

/// An abrupt exit that leaves a `finally` block: a return, or a break or
/// continue to an enclosing construct.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ExitKind {
    Return,
    Break,
    Continue,
}

/// One exit a `try` body (or `catch` body) took past its `finally`.
struct PendingExit {
    kind: ExitKind,
    /// The break or continue destination (unused for a return).
    target: HirBlockId,
    /// The construct the exit leaves: its index in `construct_exits`.
    depth: usize,
    /// Set just before the jump into the `finally`; tested after it.
    flag: u32,
    /// The blocks that jump into the `finally` for this exit.
    sources: Vec<HirBlockId>,
}

/// A `try` with a `finally` around the code being lowered.
struct FinallyFrame {
    /// How many loops and switches enclose the `try`.
    depth: usize,
    exits: Vec<PendingExit>,
    /// For a `for-of` loop's close frame: the loop's own continue block, which
    /// a continue to the loop itself does not leave.
    continue_target: Option<HirBlockId>,
    /// Where a `return` routed through this `try` keeps its value until the `finally` has run.
    return_slot: Option<u32>,
}

struct LowerCtx<'a> {
    blocks: Vec<HirBlock>,
    current_block: usize,
    locals: Locals,
    /// Set while the next block compiled is a function body: its lexical
    /// bindings are the function's own.
    function_body: bool,
    /// The slots of a loop head's `let` bindings, for the loop to renew
    /// each iteration.
    iteration_bindings: Option<Vec<u32>>,
    /// Compiling an async generator: `yield` awaits its operand.
    async_generator: bool,
    /// A static class member (or an arrow inside one): `super` is the parent
    /// class itself, not its prototype.
    static_home: bool,
    /// Set just before compiling a static class member's function.
    next_static_home: bool,
    /// Set just before compiling an arrow function, which keeps the home
    /// of the function around it.
    next_is_arrow: bool,
    /// In a constructor whose `super(...)` is part of a larger expression: the instance
    /// fields, which are set as soon as it returns.
    field_inits: Option<std::rc::Rc<Vec<Statement>>>,
    /// The function being compiled is an arrow: `this` comes from `%this`.
    is_arrow: bool,
    /// The member or call whose object is compiled next, and its chain end.
    chain_spine: Option<(NodeId, HirBlockId)>,
    /// The target of the compound assignment whose right side starts now.
    target: Option<AssignTarget>,
    /// The chain end for the member or call compiled next.
    chain_end_now: Option<HirBlockId>,
    with_object_slots: Vec<u32>,
    /// Compiling the script's top-level code: its class declarations also
    /// publish to globalThis. Function bodies keep their classes local.
    publishes_classes: bool,
    /// A named function expression's own name in its body: read-only there.
    self_name: Option<(String, u32)>,
    next_slot: u32,
    return_span: Span,
    func_index: &'a HashMap<String, u32>,
    block_func_index: Option<HashMap<String, u32>>,
    func_expr_map: &'a HashMap<NodeId, u32>,
    functions: Option<&'a mut Vec<HirFunction>>,
    functions_base: u32,
    loop_stack: Vec<(HirBlockId, HirBlockId)>,
    /// Each enclosing switch's exit, with the loop depth when it was entered:
    /// a loop entered after the switch owns the unlabeled `break`.
    switch_break_stack: Vec<(HirBlockId, usize)>,
    /// The exit block of each enclosing loop and switch, outermost first.
    construct_exits: Vec<HirBlockId>,
    /// The `try` statements with a `finally` around the code being lowered.
    finally_frames: Vec<FinallyFrame>,
    exception_regions: Vec<ExceptionRegion>,
    current_loop_label: Option<String>,
    label_map: HashMap<String, (HirBlockId, HirBlockId)>,
    /// Labels of a label set that name the loop through its innermost label.
    label_alias: HashMap<String, String>,
    /// The update expression whose operand is saved, and the slot that takes it.
    update_old: Option<(NodeId, u32)>,
    allow_function_captures: bool,
    captured_names: Vec<String>,
    outer_binding_names: OuterNames,
    with_binding_names: Vec<String>,
    inherited_with_slot_count: usize,
    strict: bool,
    /// The name under which `super` finds its class's parent (see `class_super_name`).
    super_name: String,
    /// Object literals replaced by one slot per property: the slot of the binding they were
    /// bound to, and the slot of each key.
    scalars: HashMap<u32, Vec<(String, u32)>>,
    /// The slots something reads or writes before their declaration may have run.
    needs_init: HashSet<u32>,
    /// The source names of the binding the loop head being compiled declares.
    head_names: Vec<String>,
    /// Slot names that stay unready: a `switch` runs its cases in any order.
    pinned: HashSet<String>,
    /// The parameters a default value being compiled comes before: it cannot read them yet.
    pending_params: Vec<String>,
    /// Every parameter name, while parameter defaults are compiled.
    all_params: Vec<String>,
    /// A parameter of this function is named `arguments`.
    arguments_parameter: bool,
    /// Compiling the constructor of a class with a parent.
    derived_ctor: bool,
    /// Blocks that return from a derived constructor, and the slot holding their value.
    derived_exits: Vec<usize>,
    derived_value: Option<(u32, u32)>,
    completion: Option<u32>,
    typeof_probe: bool,
    /// Direct eval code: its `this` and `new.target` are the caller's.
    eval_wrapper: bool,
    /// Parameters linked to the `arguments` object that code outside may change: slot and index.
    mapped_params: Vec<(u32, i64)>,
    /// Compiling the initializer of a class field.
    in_field_value: bool,
    /// What the function body itself declares with `let`, `const` and `class`.
    body_lexical: Vec<String>,
    /// Function code: a function declared in a block belongs to the block.
    block_functions: bool,
    /// Set just before a block's statements are compiled: they are not a function's body.
    in_block: bool,
    /// The functions declared in blocks that also copy their value to the function's `var`.
    annex_b: HashSet<NodeId>,
    /// The next block compiled is the one a labelled function was wrapped in.
    plain_block: bool,
    /// The `switch` that was just wrapped in a block for its functions.
    wrapped_switch: Option<NodeId>,
    /// The code of a script, or of an indirect eval: its declarations belong to the global scope.
    global_code: bool,
}

fn get_func_index<'a>(ctx: &'a LowerCtx<'a>) -> &'a HashMap<String, u32> {
    ctx.block_func_index.as_ref().unwrap_or(ctx.func_index)
}

fn hir_placeholder() -> HirFunction {
    use crate::diagnostics::{Position, Span};
    let span = Span::point(Position::start());
    HirFunction {
        name: None,
        params: vec![],
        is_strict: false,
        source_span: None,
        source_text: None,
        has_simple_parameter_list: true,
        num_locals: 0,
        named_locals: vec![],
        captured_names: vec![],
        rest_param_index: None,
        entry_block: 0,
        blocks: vec![HirBlock {
            id: 0,
            ops: vec![],
            terminator: HirTerminator::Return { span },
        }],
        exception_regions: vec![],
        is_generator: false,
        is_async: false,
        length: 0,
        no_construct: false,
        derived_constructor: false,
        class_constructor: false,
        given_name: None,
        sealed: None,
        calls_by_index: false,
    }
}

fn loop_stack_push(ctx: &mut LowerCtx<'_>, continue_target: HirBlockId, exit_target: HirBlockId) {
    ctx.loop_stack.push((continue_target, exit_target));
    ctx.construct_exits.push(exit_target);
}

fn loop_stack_pop(ctx: &mut LowerCtx<'_>) {
    ctx.loop_stack.pop();
    ctx.construct_exits.pop();
}


/// The entries into a `finally` block, and the local that records whether
/// the block was entered by an exception: `(normal, exception, pending)`.
/// Each `try` has its own local, so a nested `finally` cannot change it.
fn finally_entries(ctx: &mut LowerCtx<'_>, span: Span) -> (HirBlockId, HirBlockId, u32) {
    let pending = alloc_slot(ctx);
    let normal = new_block(ctx, span);
    ctx.blocks[normal as usize].ops.push(HirOp::LoadConst { value: HirConst::Bool(false), span });
    ctx.blocks[normal as usize].ops.push(HirOp::StoreLocal { id: pending, span });
    let exception = new_block(ctx, span);
    ctx.blocks[exception as usize].ops.push(HirOp::LoadConst { value: HirConst::Bool(true), span });
    ctx.blocks[exception as usize].ops.push(HirOp::StoreLocal { id: pending, span });
    (normal, exception, pending)
}

/// Points the entries of a `finally` at its block (made after them).
fn point_entries_at(ctx: &mut LowerCtx<'_>, normal: HirBlockId, exception: HirBlockId, finally_id: HirBlockId) {
    ctx.blocks[normal as usize].terminator = HirTerminator::Jump { target: finally_id };
    ctx.blocks[exception as usize].terminator = HirTerminator::Jump { target: finally_id };
}

/// The block that rethrows the exception a `finally` was entered with.
fn finally_rethrow_block(ctx: &mut LowerCtx<'_>, exception_slot: u32, span: Span) -> HirBlockId {
    let block = new_block(ctx, span);
    ctx.blocks[block as usize].ops.push(HirOp::LoadLocal { id: exception_slot, span });
    ctx.blocks[block as usize].terminator = HirTerminator::Throw { span };
    block
}
/// The slot a return that leaves a `finally` keeps its value in.
fn finally_return_slot(ctx: &mut LowerCtx<'_>) -> u32 {
    if let Some(slot) = ctx.finally_frames.last().and_then(|frame| frame.return_slot) {
        return slot;
    }
    let slot = alloc_slot(ctx);
    if let Some(frame) = ctx.finally_frames.last_mut() {
        frame.return_slot = Some(slot);
    }
    slot
}

/// Routes a return, break or continue through the innermost `finally` it
/// leaves: the exit's flag is set and the current block jumps into that
/// `finally`, which then continues the exit. Returns false when no
/// `finally` is left, and the caller emits the exit as usual.
fn route_through_finally(ctx: &mut LowerCtx<'_>, kind: ExitKind, target: HirBlockId, depth: usize, span: Span) -> bool {
    let Some(frame) = ctx.finally_frames.last() else {
        return false;
    };
    // A construct encloses the `try` when its index is below the frame's depth.
    if kind != ExitKind::Return && depth >= frame.depth {
        return false;
    }
    if kind == ExitKind::Continue && frame.continue_target == Some(target) {
        return false;
    }
    let existing = frame.exits.iter().position(|e| e.kind == kind && e.target == target);
    let flag = match existing {
        Some(i) => ctx.finally_frames.last().map(|f| f.exits[i].flag).unwrap_or(0),
        None => alloc_slot(ctx),
    };
    let current = ctx.current_block;
    ctx.blocks[current].ops.push(HirOp::LoadConst { value: HirConst::Bool(true), span });
    ctx.blocks[current].ops.push(HirOp::StoreLocal { id: flag, span });
    let frame = ctx.finally_frames.last_mut().expect("a finally frame");
    let index = match existing {
        Some(i) => i,
        None => {
            frame.exits.push(PendingExit { kind, target, depth, flag, sources: Vec::new() });
            frame.exits.len() - 1
        }
    };
    frame.exits[index].sources.push(current as HirBlockId);
    ctx.blocks[current].terminator = HirTerminator::Jump { target: 0 };
    true
}

/// The iterator of a `for-of` loop is closed when its body (or binding) is left
/// other than by finishing an iteration: by a break, return or outer jump
/// (routed through `frame`'s exits), or by a throw (the loop's own region,
/// where errors from `return()` are dropped in favor of the thrown value).
fn compile_for_of_close(
    ctx: &mut LowerCtx<'_>,
    frame: FinallyFrame,
    body_id: HirBlockId,
    iter_slot: u32,
    is_await: bool,
    exit_id: HirBlockId,
    span: Span,
) {
    let exc_slot = alloc_slot(ctx);
    let handler = new_block(ctx, span);
    ctx.exception_regions.push(ExceptionRegion {
        try_entry_block: body_id,
        handler_block: handler,
        catch_slot: exc_slot,
        is_finally: false,
    });
    let rethrow = finally_rethrow_block(ctx, exc_slot, span);
    let close_quiet = new_block(ctx, span);
    let quiet_join = emit_iterator_close(ctx, iter_slot, is_await, span, close_quiet);
    ctx.blocks[quiet_join as usize].terminator = HirTerminator::Jump { target: rethrow };
    let quiet_handler = new_block(ctx, span);
    let quiet_slot = alloc_slot(ctx);
    ctx.exception_regions.push(ExceptionRegion {
        try_entry_block: close_quiet,
        handler_block: quiet_handler,
        catch_slot: quiet_slot,
        is_finally: false,
    });
    ctx.blocks[quiet_handler as usize].terminator = HirTerminator::Jump { target: rethrow };
    ctx.blocks[handler as usize].terminator = HirTerminator::Jump { target: close_quiet };

    if !frame.exits.is_empty() {
        let close_block = new_block(ctx, span);
        let join = emit_iterator_close(ctx, iter_slot, is_await, span, close_block);
        let next = dispatch_finally_exits(ctx, frame, close_block, exit_id, span);
        ctx.blocks[join as usize].terminator = HirTerminator::Jump { target: next };
    }
}

/// Calls the iterator's `return` method (none, or nullish, does nothing) from
/// `start`, awaiting its result for `for await`. Returns the block that
/// follows the call.
fn emit_iterator_close(ctx: &mut LowerCtx<'_>, iter_slot: u32, is_await: bool, span: Span, start: HirBlockId) -> HirBlockId {
    let method = alloc_slot(ctx);
    let call = new_block(ctx, span);
    let join = new_block(ctx, span);
    ctx.current_block = start as usize;
    if !is_await {
        let lookup = new_block(ctx, span);
        let gone = new_block(ctx, span);
        let closed = alloc_slot(ctx);
        op(ctx, HirOp::LoadLocal { id: iter_slot, span });
        op(ctx, HirOp::CallBuiltin { builtin: b("Iterator", "close"), argc: 1, span });
        op(ctx, HirOp::StoreLocal { id: closed, span });
        set_term(ctx, HirTerminator::Branch { cond: closed, then_block: gone, else_block: lookup });
        ctx.current_block = gone as usize;
        op(ctx, HirOp::LoadConst { value: HirConst::Undefined, span });
        op(ctx, HirOp::StoreLocal { id: iter_slot, span });
        set_term(ctx, HirTerminator::Jump { target: join });
        ctx.current_block = lookup as usize;
    }
    op(ctx, HirOp::LoadLocal { id: iter_slot, span });
    op(ctx, HirOp::GetProp { key: "return".to_string(), span });
    op(ctx, HirOp::StoreLocal { id: method, span });
    set_term(ctx, HirTerminator::BranchNullish { cond: method, then_block: join, else_block: call });

    ctx.current_block = call as usize;
    op(ctx, HirOp::LoadLocal { id: iter_slot, span });
    op(ctx, HirOp::LoadLocal { id: method, span });
    op(ctx, HirOp::CallMethod { argc: 0, span });
    if is_await {
        op(ctx, HirOp::Await { span });
    }
    op(ctx, HirOp::CallBuiltin { builtin: b("Iterator", "requireObject"), argc: 1, span });
    op(ctx, HirOp::Pop { span });
    set_term(ctx, HirTerminator::Jump { target: join });
    join
}

/// Finishes a `finally` whose frame has been popped: each routed exit's jump
/// lands on `finally_block`, and after the finally's normal completion a
/// dispatch continues the exits that were taken. Returns the block the
/// normal completion continues at.
fn dispatch_finally_exits(
    ctx: &mut LowerCtx<'_>,
    frame: FinallyFrame,
    finally_block: HirBlockId,
    normal_next: HirBlockId,
    span: Span,
) -> HirBlockId {
    for exit in &frame.exits {
        for &source in &exit.sources {
            ctx.blocks[source as usize].terminator = HirTerminator::Jump { target: finally_block };
        }
    }
    let saved = ctx.current_block;
    let mut next = normal_next;
    let held = frame.return_slot;
    for exit in frame.exits.into_iter().rev() {
        let route_id = ctx.blocks.len() as HirBlockId;
        ctx.blocks.push(HirBlock { id: route_id, ops: Vec::new(), terminator: HirTerminator::Jump { target: 0 } });
        let check_id = ctx.blocks.len() as HirBlockId;
        ctx.blocks.push(HirBlock {
            id: check_id,
            ops: Vec::new(),
            terminator: HirTerminator::Branch { cond: exit.flag, then_block: route_id, else_block: next },
        });
        next = check_id;

        ctx.current_block = route_id as usize;
        // Reset the flag, so a later pass through this `try` starts clean.
        ctx.blocks[route_id as usize].ops.push(HirOp::LoadConst { value: HirConst::Bool(false), span });
        ctx.blocks[route_id as usize].ops.push(HirOp::StoreLocal { id: exit.flag, span });
        match exit.kind {
            ExitKind::Return => {
                let value = held.expect("a routed return has a slot");
                if ctx.finally_frames.is_empty() {
                    let block = ctx.current_block;
                    ctx.blocks[block].ops.push(HirOp::LoadLocal { id: value, span });
                    derived_return(span, ctx);
                    ctx.blocks[block].terminator = HirTerminator::Return { span };
                } else {
                    let outer = finally_return_slot(ctx);
                    op(ctx, HirOp::LoadLocal { id: value, span });
                    op(ctx, HirOp::StoreLocal { id: outer, span });
                    route_through_finally(ctx, ExitKind::Return, 0, 0, span);
                }
            }
            ExitKind::Break | ExitKind::Continue => {
                if !route_through_finally(ctx, exit.kind, exit.target, exit.depth, span) {
                    ctx.blocks[route_id as usize].terminator = HirTerminator::Jump { target: exit.target };
                }
            }
        }
    }
    ctx.current_block = saved;
    next
}

fn terminator_for_exit(ctx: &LowerCtx<'_>) -> HirTerminator {
    match &ctx.blocks[ctx.current_block].terminator {
        HirTerminator::Throw { span } => HirTerminator::Throw { span: *span },
        HirTerminator::Return { span } => HirTerminator::Return { span: *span },
        _ => HirTerminator::Return {
            span: ctx.return_span,
        },
    }
}

fn named_locals_from_map(locals: &HashMap<String, u32>) -> Vec<(String, u32)> {
    let mut named_locals: Vec<(String, u32)> = locals
        .iter()
        .map(|(name, slot)| (name.clone(), *slot))
        .collect();
    named_locals.sort_unstable();
    named_locals
}

fn visible_outer_binding_names(ctx: &LowerCtx<'_>) -> OuterNames {
    ctx.outer_binding_names.extended(ctx.locals.visible.clone())
}

/// Code a direct `eval` runs may name anything the function sees.
fn capture_for_eval(ctx: &mut LowerCtx<'_>) {
    for name in ctx.outer_binding_names.all() {
        if !name.starts_with('%') {
            get_or_alloc_capture_slot(ctx, &name);
        }
    }
}

fn get_or_alloc_capture_slot(ctx: &mut LowerCtx<'_>, name: &str) -> Option<u32> {
    if !ctx.allow_function_captures {
        return None;
    }
    if let Some(&slot) = ctx.locals.get(name) {
        return Some(slot);
    }
    let slot = ctx.next_slot;
    ctx.next_slot += 1;
    ctx.locals.insert(name.to_string(), slot);
    let name = ctx.locals.resolve(name).to_string();
    let bits = ctx.outer_binding_names.flags_of(&name);
    if bits != 0 {
        ctx.locals.flag(&name, bits);
    }
    if !ctx.captured_names.iter().any(|n| *n == name) {
        ctx.captured_names.push(name);
    }
    Some(slot)
}

/// An inner function sees the renamed block bindings of where it is made
/// (`x@3` among the outer names) under their source names.
fn inherit_outer_aliases(ctx: &mut LowerCtx<'_>) {
    let aliases = ctx.outer_binding_names.aliases();
    if !aliases.is_empty() {
        ctx.locals.scopes.push((*aliases).clone());
    }
}
/// Names in the order they came, each once.
#[derive(Default)]
struct NameList {
    names: Vec<String>,
    seen: HashSet<String>,
}

impl NameList {
    fn add(&mut self, name: &str) {
        if !self.seen.contains(name) {
            self.seen.insert(name.to_string());
            self.names.push(name.to_string());
        }
    }
}

/// Names a statement list declares lexically (`let`, `const`, `class`).
fn lexical_names_of(statements: &[Statement]) -> Vec<String> {
    let mut names = NameList::default();
    for statement in statements {
        match statement {
            Statement::LetDecl(LetDeclStmt { declarations, .. })
            | Statement::ConstDecl(ConstDeclStmt { declarations, .. }) => {
                for declaration in declarations {
                    collect_hoisted_var_names_from_binding(&declaration.binding, &mut names);
                }
            }
            Statement::ClassDecl(class) => names.add(&class.name),
            _ => {}
        }
    }
    names.names
}

/// The names a statement list declares lexically, and whether each is a `const`.
fn lexical_bindings_of(statements: &[Statement]) -> Vec<(String, bool)> {
    let mut bindings: Vec<(String, bool)> = Vec::new();
    for statement in statements {
        let (is_const, names) = match statement {
            Statement::LetDecl(_) | Statement::ClassDecl(_) => (false, lexical_names_of(std::slice::from_ref(statement))),
            Statement::ConstDecl(_) => (true, lexical_names_of(std::slice::from_ref(statement))),
            _ => continue,
        };
        for name in names {
            if !bindings.iter().any(|(known, _)| *known == name) {
                bindings.push((name, is_const));
            }
        }
    }
    bindings
}

/// Names a loop head declares with `let` or `const`.
fn loop_head_lexical_names(stmt: &Statement) -> Vec<String> {
    let mut names = Vec::new();
    match stmt {
        Statement::For(f) => {
            if let Some(init) = &f.init {
                names = lexical_names_of(std::slice::from_ref(init.as_ref()));
            }
        }
        Statement::ForIn(ForInStmt { left, .. }) | Statement::ForOf(ForOfStmt { left, .. }) => match left {
            ForInOfLeft::LetDecl(name) | ForInOfLeft::ConstDecl(name) => names.push(name.clone()),
            ForInOfLeft::LetBinding(binding) | ForInOfLeft::ConstBinding(binding) => {
                let mut bound = NameList::default();
                collect_hoisted_var_names_from_binding(binding, &mut bound);
                names = bound.names;
            }
            _ => {}
        },
        _ => {}
    }
    names
}

/// `ExpectedArgumentCount`: the parameters before the first one with a
/// default value or a rest parameter.
fn expected_argument_count(params: &[Param]) -> u32 {
    params
        .iter()
        .take_while(|param| {
            !matches!(
                param,
                Param::Default(..) | Param::Rest(_) | Param::RestPattern(_) | Param::ObjectPatternDefault(..) | Param::ArrayPatternDefault(..)
            )
        })
        .count() as u32
}

/// Eval code writes a private name without its class: it means the key of the innermost class around the call that declares it.
fn alias_private_names(aliases: &mut Vec<(String, String)>, ctx: &LowerCtx<'_>) {
    let outer = visible_outer_binding_names(ctx);
    let outer_aliases = outer.aliases();
    let mut best: HashMap<String, (u64, String)> = HashMap::default();
    let mut consider = |source: &str, target: &str| {
        let Some((base, id)) = source.rsplit_once('~') else { return };
        let Ok(id) = id.parse::<u64>() else { return };
        if class::is_private(base) && best.get(base).is_none_or(|(old, _)| *old < id) {
            best.insert(base.to_string(), (id, target.to_string()));
        }
    };
    for name in outer.all() {
        let source = name.split('@').next().unwrap_or(&name);
        consider(source, outer_aliases.get(source).map_or(name.as_str(), String::as_str));
    }
    for (source, scoped) in aliases.iter() {
        consider(source, scoped);
    }
    let mut found: Vec<_> = best.into_iter().collect();
    found.sort();
    aliases.extend(found.into_iter().map(|(base, (_, target))| (base, target)));
}

/// Tells a direct `eval` here which slot names its source names mean.
fn emit_eval_scope(ctx: &mut LowerCtx<'_>, span: Span) {
    let mut aliases: Vec<(String, String)> = Vec::new();
    for scope in &ctx.locals.scopes {
        for (source, scoped) in scope {
            aliases.retain(|(name, _)| name != source);
            aliases.push((source.clone(), scoped.clone()));
        }
    }
    alias_private_names(&mut aliases, ctx);
    use super::bytecode::{EVAL_ARGUMENTS_BINDING, EVAL_HOME_OBJECT, EVAL_IN_PARAMS, EVAL_NEW_TARGET, EVAL_NO_PARENT, EVAL_STATIC_HOME, EVAL_SUPER_PROPERTY};
    let mut flags = 0;
    if ctx.super_name != SUPER_NAME {
        flags |= EVAL_SUPER_PROPERTY;
        if ctx.super_name.starts_with(HOME_OBJECT_PREFIX) {
            flags |= EVAL_HOME_OBJECT;
        }
        if is_no_parent(&ctx.super_name) {
            flags |= EVAL_NO_PARENT;
        }
        if ctx.static_home {
            flags |= EVAL_STATIC_HOME;
        }
    }
    let sees_new_target = if ctx.is_arrow { ctx.locals.contains_key(NEW_TARGET_NAME) || ctx.outer_binding_names.contains(NEW_TARGET_NAME) } else { !ctx.global_code };
    if sees_new_target {
        flags |= EVAL_NEW_TARGET;
    }
    if !ctx.pending_params.is_empty() {
        flags |= EVAL_IN_PARAMS;
    }
    if ctx.in_field_value || (ctx.is_arrow && (ctx.locals.contains_key(FIELD_VALUE_NAME) || ctx.outer_binding_names.contains(FIELD_VALUE_NAME))) {
        flags |= super::bytecode::EVAL_FIELD_VALUE;
    }
    if (!ctx.is_arrow && !ctx.global_code) || ctx.arguments_parameter {
        flags |= EVAL_ARGUMENTS_BINDING;
    }
    let mut lexical: Vec<String> = ctx.locals.scopes.iter().flat_map(|scope| scope.iter()).filter(|(_, scoped)| ctx.locals.lexical.contains(scoped.as_str())).map(|(source, _)| source.clone()).collect();
    lexical.extend(ctx.body_lexical.iter().cloned());
    lexical.extend(ctx.all_params.iter().cloned());
    lexical.sort();
    lexical.dedup();
    let mut foreign: Vec<String> = ctx.captured_names.iter().map(|name| name.split('@').next().unwrap_or(name).to_string()).collect();
    foreign.sort();
    foreign.dedup();
    let fixed: Vec<String> = foreign.iter().chain(ctx.self_name.as_ref().map(|(name, _)| name)).filter(|name| ctx.locals.is_fixed(name)).cloned().collect();
    ctx.blocks[ctx.current_block].ops.push(HirOp::EvalScope { aliases, lexical, foreign, fixed, flags, span });
}

/// A fresh binding for each slot: closures made so far keep the old one.
fn renew_bindings(slots: &[u32], span: Span, ctx: &mut LowerCtx<'_>) {
    for &slot in slots {
        ctx.blocks[ctx.current_block].ops.push(HirOp::RenewBinding { slot, span });
    }
}

/// The catch clause: its parameter is bound only inside it.
/// The value of the script or eval code so far becomes `undefined`: the statement that follows has none of its own yet.
fn reset_completion(span: Span, ctx: &mut LowerCtx<'_>) {
    if let Some(id) = ctx.completion {
        op(ctx, HirOp::LoadConst { value: HirConst::Undefined, span });
        op(ctx, HirOp::StoreLocal { id, span });
    }
}

/// What the code so far is worth, kept while a `finally` block runs: its own value is dropped.
fn compile_finally_body(body: &Statement, ctx: &mut LowerCtx<'_>) -> Result<bool, LowerError> {
    let Some(id) = ctx.completion else { return compile_statement(body, ctx) };
    let span = body.span();
    let kept = alloc_slot(ctx);
    op(ctx, HirOp::LoadLocal { id, span });
    op(ctx, HirOp::StoreLocal { id: kept, span });
    reset_completion(span, ctx);
    let exits = compile_statement(body, ctx)?;
    if !exits {
        op(ctx, HirOp::LoadLocal { id: kept, span });
        op(ctx, HirOp::StoreLocal { id, span });
    }
    Ok(exits)
}

/// The function a realm wraps a script in, or the one the script's own code is.
fn is_script_wrapper(f: &FunctionDeclStmt) -> bool {
    f.name == "__liora_script__"
        || matches!(f.body.as_ref(), Statement::Block(block) if matches!(block.body.first(), Some(Statement::FunctionDecl(inner)) if inner.name == "__liora_script__"))
}

const EVAL_WRAPPER: &str = "__liora_eval__";
const COMPLETION_WRAPPERS: [&str; 2] = ["__liora_script__", EVAL_WRAPPER];

fn compile_catch_body(body: &Statement, param: Option<&str>, slot: u32, ctx: &mut LowerCtx<'_>) -> Result<bool, LowerError> {
    reset_completion(body.span(), ctx);
    ctx.locals.push_scope();
    if let Some(param) = param {
        // The parameter gets a slot of its own: renewing it first keeps the
        // previous catch's value for the closures that captured it, and only
        // then is this catch's exception copied in.
        let param_slot = ctx.next_slot;
        ctx.next_slot += 1;
        renew_bindings(&[param_slot], body.span(), ctx);
        ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal { id: slot, span: body.span() });
        ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal { id: param_slot, span: body.span() });
        ctx.locals.bind_scoped(param, param_slot);
    }
    let result = compile_statement(body, ctx);
    ctx.locals.pop_scope();
    result
}

#[derive(Clone, Copy)]
enum BindingStoreMode {
    Declare,
    AssignExisting,
}

fn resolve_binding_slot(
    name: &str,
    mode: BindingStoreMode,
    missing_message: &str,
    span: Span,
    ctx: &mut LowerCtx<'_>,
) -> Result<u32, LowerError> {
    match mode {
        BindingStoreMode::Declare => {
            let slot = ctx.locals.slot_or_next(name, &mut ctx.next_slot);
            Ok(slot)
        }
        BindingStoreMode::AssignExisting => ctx.locals.get(name).copied().ok_or_else(|| {
            LowerError::Unsupported(missing_message.replace("{}", name), Some(span))
        }),
    }
}

/// Stores `value_slot` (after an optional default) into the name `name`.
/// An assignment to a name that is not a local goes through the identifier
/// store, which handles captured outer bindings, globals and undeclared names.
/// Whether an assignment to `name` targets a named function expression's own
/// name. Sloppy code ignores it; strict code throws (emitted here).
fn self_name_store(name: &str, mode: BindingStoreMode, span: Span, ctx: &mut LowerCtx<'_>) -> bool {
    let is_self = matches!(mode, BindingStoreMode::AssignExisting)
        && matches!(&ctx.self_name, Some((n, slot)) if n == name && ctx.locals.get(name) == Some(slot));
    if !is_self {
        return false;
    }
    if ctx.strict {
        throw_assignment_to_constant(span, ctx);
    }
    true
}

fn throw_assignment_to_constant(span: Span, ctx: &mut LowerCtx<'_>) {
    op(ctx, HirOp::LoadConst { value: HirConst::String("Assignment to constant variable.".to_string()), span });
    op(ctx, HirOp::CallBuiltin { builtin: b("Error", "TypeError"), argc: 1, span });
    set_term(ctx, HirTerminator::Throw { span });
    let next = new_block(ctx, span);
    ctx.current_block = next as usize;
}

fn throw_not_initialized(span: Span, ctx: &mut LowerCtx<'_>) {
    op(ctx, HirOp::LoadConst { value: HirConst::String("Cannot access a binding before it is initialized".to_string()), span });
    op(ctx, HirOp::CallBuiltin { builtin: b("Error", "ReferenceError"), argc: 1, span });
    set_term(ctx, HirTerminator::Throw { span });
    let next = new_block(ctx, span);
    ctx.current_block = next as usize;
}

/// A lexical binding of the scope being entered: `uninitialized` until its declaration runs.
fn note_lexical(name: &str, is_const: bool, ctx: &mut LowerCtx<'_>) {
    let slot_name = ctx.locals.resolve(name).to_string();
    ctx.locals.lexical.insert(slot_name.clone());
    ctx.locals.flag(&slot_name, UNREADY | if is_const { CONSTANT } else { 0 });
}

/// The binding's declaration ran. The bindings of a `switch` stay unready: its cases run in any order.
fn note_initialized(name: &str, ctx: &mut LowerCtx<'_>) {
    if !ctx.pinned.contains(ctx.locals.resolve(name)) {
        ctx.locals.mark_ready(name);
    }
}

/// After a read of `name` that is in `slot`: stops when it was not initialized yet.
fn guard_read(name: &str, slot: u32, span: Span, ctx: &mut LowerCtx<'_>) {
    if ctx.pending_params.iter().any(|param| param == name) {
        throw_not_initialized(span, ctx);
        op(ctx, HirOp::LoadConst { value: HirConst::Undefined, span });
        return;
    }
    if ctx.locals.is_unready(name) {
        ctx.needs_init.insert(slot);
        op(ctx, HirOp::CheckInit { span });
    }
}

/// Before a store to `name`, which is in `slot`, other than the one that declares it.
fn guard_write(name: &str, slot: u32, span: Span, ctx: &mut LowerCtx<'_>) -> bool {
    if ctx.pending_params.iter().any(|param| param == name) {
        throw_not_initialized(span, ctx);
        return false;
    }
    if ctx.locals.is_unready(name) {
        ctx.needs_init.insert(slot);
        op(ctx, HirOp::LoadLocal { id: slot, span });
        op(ctx, HirOp::CheckInit { span });
        op(ctx, HirOp::Pop { span });
    }
    if ctx.locals.is_constant(name) {
        throw_assignment_to_constant(span, ctx);
    }
    if ctx.locals.is_fixed(name) {
        if !ctx.strict {
            return true;
        }
        throw_assignment_to_constant(span, ctx);
    }
    false
}

/// A function that sees `captured` was made: it may run before the declarations of those that are not initialized.
fn note_closure(captured: &[String], ctx: &mut LowerCtx<'_>) {
    for name in captured {
        if ctx.locals.visible.flags.is_unready(name)
            && let Some(&slot) = ctx.locals.slots.get(name.as_str())
        {
            ctx.needs_init.insert(slot);
        }
    }
}

/// Whether a read or write of `name` needs more than the plain slot.
fn is_guarded(name: &str, ctx: &LowerCtx<'_>) -> bool {
    ctx.locals.is_unready(name) || ctx.locals.is_constant(name) || ctx.locals.is_fixed(name)
}

/// Settles the declarations: those nothing can see before they ran become plain stores or nothing.
fn settle_declarations(blocks: &mut [HirBlock], needs_init: &HashSet<u32>) {
    for block in blocks {
        if !block.ops.iter().any(|o| matches!(o, HirOp::Declare { .. })) {
            continue;
        }
        let ops = std::mem::take(&mut block.ops);
        for o in ops {
            let HirOp::Declare { slot, start, span } = o else {
                block.ops.push(o);
                continue;
            };
            let needed = needs_init.contains(&slot);
            let value = match (start, needed) {
                (Start::Entry, false) | (Start::Undefined, true) => HirConst::Undefined,
                (Start::Entry | Start::Uninitialized, true) => HirConst::Uninit,
                (Start::Uninitialized | Start::Undefined, _) => continue,
            };
            block.ops.push(HirOp::LoadConst { value, span });
            block.ops.push(HirOp::StoreLocal { id: slot, span });
        }
    }
}

fn store_name_from_slot(
    name: &str,
    mode: BindingStoreMode,
    missing_message: &str,
    value_slot: u32,
    default_init: Option<&Expression>,
    span: Span,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    if matches!(mode, BindingStoreMode::AssignExisting) && !ctx.locals.contains_key(name) {
        let source_slot = match default_init {
            Some(_) => {
                let merged = alloc_slot(ctx);
                store_binding_value(merged, value_slot, default_init, span, ctx)?;
                merged
            }
            None => value_slot,
        };
        let id = IdentifierExpr { id: crate::frontend::ast::NodeId(0), span, name: name.to_string() };
        return store_identifier_from_slot_default(&id, source_slot, span, ctx);
    }
    if self_name_store(name, mode, span, ctx) {
        return Ok(());
    }
    let target_slot = resolve_binding_slot(name, mode, missing_message, span, ctx)?;
    if matches!(mode, BindingStoreMode::AssignExisting) && guard_write(name, target_slot, span, ctx) {
        return Ok(());
    }
    store_binding_value(target_slot, value_slot, default_init, span, ctx)
}

fn store_binding_value(
    target_slot: u32,
    value_slot: u32,
    default_init: Option<&Expression>,
    span: Span,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    if let Some(default_expr) = default_init {
        let cond_slot = ctx.next_slot;
        ctx.next_slot += 1;
        ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
            id: value_slot,
            span,
        });
        ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
            value: HirConst::Undefined,
            span,
        });
        ctx.blocks[ctx.current_block]
            .ops
            .push(HirOp::StrictEq { span });
        ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
            id: cond_slot,
            span,
        });
        let default_block_id = ctx.blocks.len() as HirBlockId;
        ctx.blocks.push(HirBlock {
            id: default_block_id,
            ops: Vec::new(),
            terminator: HirTerminator::Jump { target: 0 },
        });
        let non_default_block_id = ctx.blocks.len() as HirBlockId;
        ctx.blocks.push(HirBlock {
            id: non_default_block_id,
            ops: Vec::new(),
            terminator: HirTerminator::Jump { target: 0 },
        });
        let merge_block_id = ctx.blocks.len() as HirBlockId;
        ctx.blocks.push(HirBlock {
            id: merge_block_id,
            ops: Vec::new(),
            terminator: HirTerminator::Jump { target: 0 },
        });
        ctx.blocks[ctx.current_block].terminator = HirTerminator::Branch {
            cond: cond_slot,
            then_block: default_block_id,
            else_block: non_default_block_id,
        };
        ctx.current_block = default_block_id as usize;
        compile_expression(default_expr, ctx)?;
        ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
            id: target_slot,
            span,
        });
        ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump {
            target: merge_block_id,
        };
        ctx.current_block = non_default_block_id as usize;
        ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
            id: value_slot,
            span,
        });
        ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
            id: target_slot,
            span,
        });
        ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump {
            target: merge_block_id,
        };
        ctx.current_block = merge_block_id as usize;
    } else {
        ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
            id: value_slot,
            span,
        });
        ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
            id: target_slot,
            span,
        });
    }
    Ok(())
}

fn store_value_to_expression(
    expr: &Expression,
    value_slot: u32,
    default_init: Option<&Expression>,
    span: Span,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    store_value_to_target(expr, value_slot, default_init, None, span, ctx)
}

/// The object and the key slots of a property target, evaluated ahead of the value it takes.
type PreparedTarget = (u32, Option<u32>);

fn prepare_target(expr: &Expression, span: Span, ctx: &mut LowerCtx<'_>) -> Result<Option<PreparedTarget>, LowerError> {
    let Expression::Member(m) = expr else { return Ok(None) };
    if is_super_member(m) {
        return Ok(None);
    }
    compile_expression(&m.object, ctx)?;
    let object = alloc_slot(ctx);
    op(ctx, HirOp::StoreLocal { id: object, span });
    let MemberProperty::Expression(key) = &m.property else { return Ok(Some((object, None))) };
    compile_expression(key, ctx)?;
    let key_slot = alloc_slot(ctx);
    op(ctx, HirOp::StoreLocal { id: key_slot, span });
    Ok(Some((object, Some(key_slot))))
}

fn store_value_to_target(
    expr: &Expression,
    value_slot: u32,
    default_init: Option<&Expression>,
    prepared: Option<PreparedTarget>,
    span: Span,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    let effective_slot = if let Some(default_expr) = default_init {
        let merge_slot = ctx.next_slot;
        ctx.next_slot += 1;
        let cond_slot = ctx.next_slot;
        ctx.next_slot += 1;
        ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
            id: value_slot,
            span,
        });
        ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
            value: HirConst::Undefined,
            span,
        });
        ctx.blocks[ctx.current_block]
            .ops
            .push(HirOp::StrictEq { span });
        ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
            id: cond_slot,
            span,
        });
        let default_block_id = ctx.blocks.len() as HirBlockId;
        ctx.blocks.push(HirBlock {
            id: default_block_id,
            ops: Vec::new(),
            terminator: HirTerminator::Jump { target: 0 },
        });
        let non_default_block_id = ctx.blocks.len() as HirBlockId;
        ctx.blocks.push(HirBlock {
            id: non_default_block_id,
            ops: Vec::new(),
            terminator: HirTerminator::Jump { target: 0 },
        });
        let merge_block_id = ctx.blocks.len() as HirBlockId;
        ctx.blocks.push(HirBlock {
            id: merge_block_id,
            ops: Vec::new(),
            terminator: HirTerminator::Jump { target: 0 },
        });
        ctx.blocks[ctx.current_block].terminator = HirTerminator::Branch {
            cond: cond_slot,
            then_block: default_block_id,
            else_block: non_default_block_id,
        };
        ctx.current_block = default_block_id as usize;
        compile_expression(default_expr, ctx)?;
        ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
            id: merge_slot,
            span,
        });
        ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump {
            target: merge_block_id,
        };
        ctx.current_block = non_default_block_id as usize;
        ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
            id: value_slot,
            span,
        });
        ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
            id: merge_slot,
            span,
        });
        ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump {
            target: merge_block_id,
        };
        ctx.current_block = merge_block_id as usize;
        merge_slot
    } else {
        value_slot
    };
    match expr {
        Expression::Member(m) if is_super_member(m) => emit_super_store(m, None, effective_slot, ctx, span)?,
        Expression::Member(m) => {
            match prepared {
                Some((object, _)) => op(ctx, HirOp::LoadLocal { id: object, span }),
                None => compile_expression(&m.object, ctx)?,
            }
            // SetProp takes [value, obj] with the object on top and leaves the
            // value behind; the store is a statement here, so drop it.
            match &m.property {
                MemberProperty::Identifier(key) if class::is_private(key) => {
                    op(ctx, HirOp::LoadLocal { id: effective_slot, span });
                    class::write_value(key, span, ctx)?;
                    op(ctx, HirOp::Pop { span });
                }
                MemberProperty::Identifier(key) => {
                    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
                        id: effective_slot,
                        span,
                    });
                    ctx.blocks[ctx.current_block].ops.push(HirOp::Swap { span });
                    ctx.blocks[ctx.current_block].ops.push(HirOp::SetProp {
                        key: key.clone(),
                        span,
                    });
                    ctx.blocks[ctx.current_block].ops.push(HirOp::Pop { span });
                }
                MemberProperty::Expression(key_expr) => {
                    match prepared {
                        Some((_, Some(key))) => op(ctx, HirOp::LoadLocal { id: key, span }),
                        _ => compile_expression(key_expr, ctx)?,
                    }
                    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
                        id: effective_slot,
                        span,
                    });
                    ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::SetPropDyn { span });
                    ctx.blocks[ctx.current_block].ops.push(HirOp::Pop { span });
                }
            }
        }
        Expression::Identifier(id) => store_identifier_from_slot_default(id, effective_slot, span, ctx)?,
        Expression::Call(_) => {
            compile_expression(expr, ctx)?;
            op(ctx, HirOp::Pop { span });
            op(ctx, HirOp::LoadConst { value: HirConst::String("Invalid left-hand side in assignment".to_string()), span });
            op(ctx, HirOp::CallBuiltin { builtin: b("Error", "ReferenceError"), argc: 1, span });
            set_term(ctx, HirTerminator::Throw { span });
            let rest = new_block(ctx, span);
            ctx.current_block = rest as usize;
        }
        _ => {
            return Err(LowerError::Unsupported(
                "object pattern target must be identifier or member expression".to_string(),
                Some(span),
            ));
        }
    }
    Ok(())
}

/// A key an object pattern took before its rest element.
enum Excluded {
    Name(String),
    Slot(u32),
}

fn compile_binding_from_slot(
    binding: &Binding,
    source_slot: u32,
    mode: BindingStoreMode,
    missing_message: &str,
    span: Span,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    match binding {
        Binding::Target(expr) => {
            store_value_to_expression(expr, source_slot, None, span, ctx)?;
        }
        Binding::Ident(name) if matches!(mode, BindingStoreMode::AssignExisting) && !ctx.locals.contains_key(name) => {
            // Not a local: a captured outer binding, a global, or undeclared.
            let id = IdentifierExpr { id: crate::frontend::ast::NodeId(0), span, name: name.clone() };
            store_identifier_from_slot_default(&id, source_slot, span, ctx)?;
        }
        Binding::Ident(name) if self_name_store(name, mode, span, ctx) => {}
        Binding::Ident(name) => {
            let target_slot = resolve_binding_slot(name, mode, missing_message, span, ctx)?;
            if matches!(mode, BindingStoreMode::AssignExisting) && guard_write(name, target_slot, span, ctx) {
                return Ok(());
            }
            ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
                id: source_slot,
                span,
            });
            ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                id: target_slot,
                span,
            });
        }
        Binding::ObjectPattern(props) => {
            use crate::frontend::ast::ObjectPatternTarget;
            if props.first().is_none_or(|prop| prop.rest) {
                op(ctx, HirOp::LoadLocal { id: source_slot, span });
                op(ctx, HirOp::CallBuiltin { builtin: b("Object", "requireObjectCoercible"), argc: 1, span });
                op(ctx, HirOp::Pop { span });
            }
            let has_rest = props.iter().any(|prop| prop.rest);
            let mut excluded: Vec<Excluded> = Vec::new();
            for prop in props {
                if prop.rest {
                    let rest_slot = ctx.next_slot;
                    ctx.next_slot += 1;
                    op(ctx, HirOp::NewObject { span });
                    op(ctx, HirOp::StoreLocal { id: rest_slot, span });
                    op(ctx, HirOp::LoadLocal { id: rest_slot, span });
                    op(ctx, HirOp::LoadLocal { id: source_slot, span });
                    for key in &excluded {
                        match key {
                            Excluded::Name(name) => op(ctx, HirOp::LoadConst { value: HirConst::String(name.clone()), span }),
                            Excluded::Slot(slot) => op(ctx, HirOp::LoadLocal { id: *slot, span }),
                        }
                    }
                    op(ctx, HirOp::CallBuiltin { builtin: b("Object", "copyData"), argc: 2 + excluded.len() as u32, span });
                    op(ctx, HirOp::Pop { span });
                    match &prop.target {
                        ObjectPatternTarget::Ident(name) => {
                            store_name_from_slot(name, mode, missing_message, rest_slot, None, span, ctx)?;

                        }
                        ObjectPatternTarget::Expr(expr) => {
                            store_value_to_expression(expr, rest_slot, None, span, ctx)?;
                        }
                        ObjectPatternTarget::Pattern(pattern) => match pattern.as_ref() {
                            crate::frontend::ast::Binding::Target(expr) => {
                                store_value_to_expression(expr, rest_slot, None, span, ctx)?;
                            }
                            _ => {
                                return Err(LowerError::Unsupported(
                                    "nested object rest pattern".to_string(),
                                    None,
                                ));
                            }
                        },
                    }
                    continue;
                }
                let value_slot = ctx.next_slot;
                ctx.next_slot += 1;
                ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
                    id: source_slot,
                    span,
                });
                let member_target = match &prop.target {
                    ObjectPatternTarget::Pattern(nested) => match nested.as_ref() {
                        crate::frontend::ast::Binding::Target(expr) => Some(expr.as_ref()),
                        _ => None,
                    },
                    ObjectPatternTarget::Expr(expr) => Some(expr),
                    ObjectPatternTarget::Ident(_) => None,
                };
                let mut prepared = None;
                if let Some(computed) = &prop.computed {
                    compile_expression(computed, ctx)?;
                    if has_rest {
                        op(ctx, HirOp::ToPropertyKey { span });
                        op(ctx, HirOp::Dup { span });
                        let key_slot = alloc_slot(ctx);
                        op(ctx, HirOp::StoreLocal { id: key_slot, span });
                        excluded.push(Excluded::Slot(key_slot));
                    } else if member_target.is_some() {
                        op(ctx, HirOp::ToPropertyKey { span });
                    }
                    if let Some(expr) = member_target {
                        prepared = prepare_target(expr, span, ctx)?;
                    }
                    ctx.blocks[ctx.current_block].ops.push(HirOp::GetPropDyn { span });
                } else {
                    excluded.push(Excluded::Name(prop.key.clone()));
                    if let Some(expr) = member_target {
                        prepared = prepare_target(expr, span, ctx)?;
                    }
                    ctx.blocks[ctx.current_block].ops.push(HirOp::GetProp {
                        key: prop.key.clone(),
                        span,
                    });
                }
                ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                    id: value_slot,
                    span,
                });
                match &prop.target {
                    ObjectPatternTarget::Ident(name) => {
                        store_name_from_slot(
                            name,
                            mode,
                            missing_message,
                            value_slot,
                            prop.default_init.as_deref(),
                            span,
                            ctx,
                        )?;
                    }
                    ObjectPatternTarget::Expr(expr) => {
                        store_value_to_target(expr, value_slot, prop.default_init.as_deref(), prepared, span, ctx)?;
                    }
                    ObjectPatternTarget::Pattern(_) if member_target.is_some() => {
                        if let Some(expr) = member_target {
                            store_value_to_target(expr, value_slot, prop.default_init.as_deref(), prepared, span, ctx)?;
                        }
                    }
                    ObjectPatternTarget::Pattern(nested) => {
                        let effective_slot = if let Some(ref def) = prop.default_init {
                            let merge_slot = ctx.next_slot;
                            ctx.next_slot += 1;
                            store_binding_value(merge_slot, value_slot, Some(def), span, ctx)?;
                            merge_slot
                        } else {
                            value_slot
                        };
                        compile_binding_from_slot(
                            nested,
                            effective_slot,
                            mode,
                            missing_message,
                            span,
                            ctx,
                        )?;
                    }
                }
            }
        }
        Binding::ArrayPattern(elems) => {
            let slots = ArrayPatSlots {
                source: source_slot,
                iter: ctx.next_slot,
                done: ctx.next_slot + 1,
                result: ctx.next_slot + 2,
                ret: ctx.next_slot + 3,
                fast: ctx.next_slot + 4,
            };
            ctx.next_slot += 5;
            op(ctx, HirOp::LoadLocal { id: source_slot, span });
            op(ctx, HirOp::LoadConst { value: HirConst::Int(i64::from(b("Array", "values"))), span });
            op(ctx, HirOp::CallBuiltin { builtin: b("Iterator", "isFastArray"), argc: 2, span });
            op(ctx, HirOp::StoreLocal { id: slots.fast, span });
            let get_iter = new_block(ctx, span);
            let ready = new_block(ctx, span);
            set_term(ctx, HirTerminator::Branch { cond: slots.fast, then_block: ready, else_block: get_iter });
            ctx.current_block = get_iter as usize;
            op(ctx, HirOp::LoadLocal { id: source_slot, span });
            op(ctx, HirOp::CallBuiltin { builtin: b("Iterator", "getIterator"), argc: 1, span });
            op(ctx, HirOp::StoreLocal { id: slots.iter, span });
            set_term(ctx, HirTerminator::Jump { target: ready });
            ctx.current_block = ready as usize;
            op(ctx, HirOp::LoadConst { value: HirConst::Bool(false), span });
            op(ctx, HirOp::StoreLocal { id: slots.done, span });
            // The elements are guarded: an abrupt completion there (a throw,
            // or a `return` resuming a `yield` in a default) closes the iterator.
            let exc_slot = alloc_slot(ctx);
            let guarded = new_block(ctx, span);
            set_term(ctx, HirTerminator::Jump { target: guarded });
            ctx.current_block = guarded as usize;
            ctx.finally_frames.push(FinallyFrame {
                depth: ctx.construct_exits.len(),
                exits: Vec::new(),
                continue_target: None,
                return_slot: None,
            });
            for (position, elem) in elems.iter().enumerate() {
                let prepared = match &elem.binding {
                    Some(Binding::Target(expr)) => prepare_target(expr, span, ctx)?,
                    _ => None,
                };
                let value_slot = ctx.next_slot;
                ctx.next_slot += 1;
                if elem.rest {
                    emit_array_rest(slots, position, value_slot, span, ctx);
                } else {
                    emit_array_step(slots, position, value_slot, span, ctx);
                }
                if let Some(binding) = &elem.binding {
                    match binding {
                        Binding::Target(expr) => {
                            store_value_to_target(expr, value_slot, elem.default_init.as_deref(), prepared, span, ctx)?;
                        }
                        Binding::Ident(name) => {
                            store_name_from_slot(
                                name,
                                mode,
                                missing_message,
                                value_slot,
                                elem.default_init.as_deref(),
                                span,
                                ctx,
                            )?;
                        }
                        Binding::ObjectPattern(_) | Binding::ArrayPattern(_) => {
                            let effective_slot = if let Some(default_expr) = &elem.default_init {
                                let merge_slot = ctx.next_slot;
                                ctx.next_slot += 1;
                                store_binding_value(
                                    merge_slot,
                                    value_slot,
                                    Some(default_expr.as_ref()),
                                    span,
                                    ctx,
                                )?;
                                merge_slot
                            } else {
                                value_slot
                            };
                            compile_binding_from_slot(
                                binding,
                                effective_slot,
                                mode,
                                missing_message,
                                span,
                                ctx,
                            )?;
                        }
                    }
                }
            }
            let frame = ctx.finally_frames.pop().expect("the pattern's close frame");
            let handler = new_block(ctx, span);
            ctx.exception_regions.push(ExceptionRegion {
                try_entry_block: guarded,
                handler_block: handler,
                catch_slot: exc_slot,
                is_finally: false,
            });
            emit_array_close(slots, span, ctx);
            let normal_end = ctx.current_block as HirBlockId;
            compile_array_abrupt_close(slots, frame, handler, exc_slot, normal_end, span, ctx);
            ctx.current_block = normal_end as usize;
        }
    }
    Ok(())
}

/// The abrupt completions of an array pattern: a throw from `handler` (the
/// guarded elements' region) closes the iterator when it is not done, quietly,
/// then rethrows; a `return` routed out of the elements closes it and goes on.
fn compile_array_abrupt_close(
    s: ArrayPatSlots,
    frame: FinallyFrame,
    handler: HirBlockId,
    exc_slot: u32,
    normal_end: HirBlockId,
    span: Span,
    ctx: &mut LowerCtx<'_>,
) {
    let rethrow = finally_rethrow_block(ctx, exc_slot, span);
    let check_done = new_block(ctx, span);
    let close_quiet = new_block(ctx, span);
    ctx.blocks[handler as usize].terminator = HirTerminator::Branch { cond: s.fast, then_block: rethrow, else_block: check_done };
    ctx.blocks[check_done as usize].terminator = HirTerminator::Branch { cond: s.done, then_block: rethrow, else_block: close_quiet };
    let quiet_join = emit_iterator_close(ctx, s.iter, false, span, close_quiet);
    ctx.blocks[quiet_join as usize].terminator = HirTerminator::Jump { target: rethrow };
    let quiet_handler = new_block(ctx, span);
    let quiet_slot = alloc_slot(ctx);
    ctx.exception_regions.push(ExceptionRegion {
        try_entry_block: close_quiet,
        handler_block: quiet_handler,
        catch_slot: quiet_slot,
        is_finally: false,
    });
    ctx.blocks[quiet_handler as usize].terminator = HirTerminator::Jump { target: rethrow };

    if !frame.exits.is_empty() {
        let close_block = new_block(ctx, span);
        ctx.current_block = close_block as usize;
        emit_array_close(s, span, ctx);
        let join = ctx.current_block as HirBlockId;
        let next = dispatch_finally_exits(ctx, frame, close_block, normal_end, span);
        ctx.blocks[join as usize].terminator = HirTerminator::Jump { target: next };
    }
}

/// Slots of one array pattern: the source value, its iterator (unused when `fast`),
/// the done flag, scratch for the step result and the `return` method, and whether
/// the source is a plain array read by position.
#[derive(Clone, Copy)]
struct ArrayPatSlots {
    source: u32,
    iter: u32,
    done: u32,
    result: u32,
    ret: u32,
    fast: u32,
}

/// One step of an array pattern: `value` gets the next value, or undefined once
/// the iterator is done. Plain arrays are read by index; others use `next()`.
fn emit_array_step(s: ArrayPatSlots, position: usize, value: u32, span: Span, ctx: &mut LowerCtx<'_>) {
    let by_index = new_block(ctx, span);
    let check = new_block(ctx, span);
    let step = new_block(ctx, span);
    let take = new_block(ctx, span);
    let undef = new_block(ctx, span);
    let join = new_block(ctx, span);
    set_term(ctx, HirTerminator::Branch { cond: s.fast, then_block: by_index, else_block: check });

    ctx.current_block = by_index as usize;
    op(ctx, HirOp::LoadLocal { id: s.source, span });
    op(ctx, HirOp::LoadConst { value: HirConst::Int(position as i64), span });
    op(ctx, HirOp::GetPropDyn { span });
    op(ctx, HirOp::StoreLocal { id: value, span });
    set_term(ctx, HirTerminator::Jump { target: join });

    ctx.current_block = check as usize;
    set_term(ctx, HirTerminator::Branch { cond: s.done, then_block: undef, else_block: step });

    ctx.current_block = step as usize;
    // An error from `next` (or reading the result) leaves the iterator done:
    // it is not closed.
    op(ctx, HirOp::LoadConst { value: HirConst::Bool(true), span });
    op(ctx, HirOp::StoreLocal { id: s.done, span });
    op(ctx, HirOp::LoadLocal { id: s.iter, span });
    op(ctx, HirOp::Dup { span });
    op(ctx, HirOp::GetProp { key: "next".to_string(), span });
    op(ctx, HirOp::CallMethod { argc: 0, span });
    op(ctx, HirOp::StoreLocal { id: s.result, span });
    op(ctx, HirOp::LoadLocal { id: s.result, span });
    op(ctx, HirOp::GetProp { key: "done".to_string(), span });
    op(ctx, HirOp::StoreLocal { id: s.done, span });
    set_term(ctx, HirTerminator::Branch { cond: s.done, then_block: undef, else_block: take });

    ctx.current_block = take as usize;
    op(ctx, HirOp::LoadConst { value: HirConst::Bool(true), span });
    op(ctx, HirOp::StoreLocal { id: s.done, span });
    op(ctx, HirOp::LoadLocal { id: s.result, span });
    op(ctx, HirOp::GetProp { key: "value".to_string(), span });
    op(ctx, HirOp::StoreLocal { id: value, span });
    op(ctx, HirOp::LoadConst { value: HirConst::Bool(false), span });
    op(ctx, HirOp::StoreLocal { id: s.done, span });
    set_term(ctx, HirTerminator::Jump { target: join });

    ctx.current_block = undef as usize;
    op(ctx, HirOp::LoadConst { value: HirConst::Undefined, span });
    op(ctx, HirOp::StoreLocal { id: value, span });
    set_term(ctx, HirTerminator::Jump { target: join });

    ctx.current_block = join as usize;
}

/// The `...rest` element of an array pattern: `arr` gets the remaining values.
fn emit_array_rest(s: ArrayPatSlots, position: usize, arr: u32, span: Span, ctx: &mut LowerCtx<'_>) {
    let item = ctx.next_slot;
    ctx.next_slot += 1;
    let by_slice = new_block(ctx, span);
    let collect = new_block(ctx, span);
    let head = new_block(ctx, span);
    let append = new_block(ctx, span);
    let end = new_block(ctx, span);
    set_term(ctx, HirTerminator::Branch { cond: s.fast, then_block: by_slice, else_block: collect });

    ctx.current_block = by_slice as usize;
    op(ctx, HirOp::LoadLocal { id: s.source, span });
    op(ctx, HirOp::LoadConst { value: HirConst::Int(position as i64), span });
    op(ctx, HirOp::CallBuiltin { builtin: b("Array", "slice"), argc: 2, span });
    op(ctx, HirOp::StoreLocal { id: arr, span });
    set_term(ctx, HirTerminator::Jump { target: end });

    ctx.current_block = collect as usize;
    op(ctx, HirOp::NewArray { span });
    op(ctx, HirOp::StoreLocal { id: arr, span });
    set_term(ctx, HirTerminator::Jump { target: head });

    ctx.current_block = head as usize;
    emit_array_step(s, position, item, span, ctx);
    set_term(ctx, HirTerminator::Branch { cond: s.done, then_block: end, else_block: append });

    ctx.current_block = append as usize;
    op(ctx, HirOp::LoadLocal { id: arr, span });
    op(ctx, HirOp::LoadLocal { id: item, span });
    op(ctx, HirOp::Append { span });
    op(ctx, HirOp::Pop { span });
    set_term(ctx, HirTerminator::Jump { target: head });

    ctx.current_block = end as usize;
}

/// IteratorClose after an array pattern that finished without exhausting a
/// real iterator: calls its `return` method when there is one.
fn emit_array_close(s: ArrayPatSlots, span: Span, ctx: &mut LowerCtx<'_>) {
    let check_done = new_block(ctx, span);
    let check = new_block(ctx, span);
    let call = new_block(ctx, span);
    let end = new_block(ctx, span);
    set_term(ctx, HirTerminator::Branch { cond: s.fast, then_block: end, else_block: check_done });

    ctx.current_block = check_done as usize;
    set_term(ctx, HirTerminator::Branch { cond: s.done, then_block: end, else_block: check });

    ctx.current_block = check as usize;
    op(ctx, HirOp::LoadLocal { id: s.iter, span });
    op(ctx, HirOp::GetProp { key: "return".to_string(), span });
    op(ctx, HirOp::StoreLocal { id: s.ret, span });
    set_term(ctx, HirTerminator::BranchNullish { cond: s.ret, then_block: end, else_block: call });

    ctx.current_block = call as usize;
    op(ctx, HirOp::LoadLocal { id: s.iter, span });
    op(ctx, HirOp::LoadLocal { id: s.ret, span });
    op(ctx, HirOp::CallMethod { argc: 0, span });
    op(ctx, HirOp::CallBuiltin { builtin: b("Iterator", "requireObject"), argc: 1, span });
    op(ctx, HirOp::Pop { span });
    set_term(ctx, HirTerminator::Jump { target: end });

    ctx.current_block = end as usize;
}

/// `yield* iterable`, with the iterable on the stack. Each step calls the inner
/// iterator's `next` with what the generator was resumed with, and yields the
/// inner result's `value`. A resumption with `throw` is forwarded to the inner
/// iterator's `throw` method (the handler below). The expression's value is the
/// inner result's `value` once that result is done.
/// After a `yield` (its resumed value on the stack): a resumption by `return`
/// returns that value from here, through any `finally` blocks around it.
fn compile_resume_return_check(span: Span, ctx: &mut LowerCtx<'_>) {
    let flag = alloc_slot(ctx);
    let return_block = new_block(ctx, span);
    let next_block = new_block(ctx, span);
    op(ctx, HirOp::ResumeIsReturn { span });
    op(ctx, HirOp::StoreLocal { id: flag, span });
    set_term(ctx, HirTerminator::Branch { cond: flag, then_block: return_block, else_block: next_block });

    ctx.current_block = return_block as usize;
    if ctx.async_generator {
        op(ctx, HirOp::Await { span });
    }
    if ctx.finally_frames.is_empty() {
        set_term(ctx, HirTerminator::Return { span });
    } else {
        let slot = finally_return_slot(ctx);
        op(ctx, HirOp::StoreLocal { id: slot, span });
        route_through_finally(ctx, ExitKind::Return, 0, 0, span);
    }
    ctx.current_block = next_block as usize;
}

fn compile_for_in_of_left_from_slot(
    left: &ForInOfLeft,
    source_slot: u32,
    loop_name: &str,
    span: Span,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    let missing_message = if loop_name == "for-in" {
        "for-in variable '{}' not in scope"
    } else {
        "for-of variable '{}' not in scope"
    };
    match left {
        ForInOfLeft::VarDecl(name) | ForInOfLeft::LetDecl(name) | ForInOfLeft::ConstDecl(name) => {
            let binding = Binding::Ident(name.clone());
            compile_binding_from_slot(
                &binding,
                source_slot,
                BindingStoreMode::Declare,
                missing_message,
                span,
                ctx,
            )
        }
        // `for (x in o)` assigns as `x = key` would: a local, a captured
        // variable, or a global.
        ForInOfLeft::Identifier(name) => {
            let target = IdentifierExpr { id: NodeId(0), span, name: name.clone() };
            store_identifier_from_slot_default(&target, source_slot, span, ctx)
        }
        ForInOfLeft::VarBinding(binding)
        | ForInOfLeft::LetBinding(binding)
        | ForInOfLeft::ConstBinding(binding) => compile_binding_from_slot(
            binding,
            source_slot,
            BindingStoreMode::Declare,
            missing_message,
            span,
            ctx,
        ),
        ForInOfLeft::Pattern(binding) => compile_binding_from_slot(
            binding,
            source_slot,
            BindingStoreMode::AssignExisting,
            missing_message,
            span,
            ctx,
        ),
    }
}

fn compile_declarator(
    decl: &crate::frontend::ast::VarDeclarator,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    compile_declarator_binding(decl, ctx)?;
    for name in decl.binding.names() {
        note_initialized(name, ctx);
    }
    Ok(())
}

fn compile_declarator_binding(
    decl: &crate::frontend::ast::VarDeclarator,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    match &decl.binding {
        crate::frontend::ast::Binding::Target(_) => {
            return Err(LowerError::Unsupported("member target in a declaration".to_string(), Some(decl.span)));
        }
        crate::frontend::ast::Binding::Ident(name) => {
            let slot = ctx.locals.slot_or_next(&name, &mut ctx.next_slot);
            if decl.init.is_none() && ctx.locals.is_unready(name) {
                op(ctx, HirOp::Declare { slot, start: Start::Undefined, span: decl.span });
            }
            if let Some(ref init) = decl.init {
                compile_expression(init, ctx)?;
                let active_with_slots: Vec<u32> =
                    if ctx.with_object_slots.len() > ctx.inherited_with_slot_count {
                        ctx.with_object_slots[ctx.inherited_with_slot_count..].to_vec()
                    } else {
                        Vec::new()
                    };
                if active_with_slots.is_empty() {
                    ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                        id: slot,
                        span: decl.span,
                    });
                    if !ctx.allow_function_captures {
                        ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
                            value: HirConst::Global("globalThis".to_string()),
                            span: decl.span,
                        });
                        ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
                            id: slot,
                            span: decl.span,
                        });
                        ctx.blocks[ctx.current_block]
                            .ops
                            .push(HirOp::Swap { span: decl.span });
                        ctx.blocks[ctx.current_block].ops.push(HirOp::SetProp {
                            key: name.clone(),
                            span: decl.span,
                        });
                        ctx.blocks[ctx.current_block]
                            .ops
                            .push(HirOp::Pop { span: decl.span });
                    }
                } else {
                    let value_slot = alloc_slot(ctx);
                    op(
                        ctx,
                        HirOp::StoreLocal {
                            id: value_slot,
                            span: decl.span,
                        },
                    );

                    let merge_block = new_block(ctx, decl.span);
                    for with_slot in active_with_slots.iter().rev() {
                        let cond_slot =
                            emit_with_has_binding_check(*with_slot, name, decl.span, ctx);
                        let found_block = new_block(ctx, decl.span);
                        let miss_block = new_block(ctx, decl.span);
                        set_term(
                            ctx,
                            HirTerminator::Branch {
                                cond: cond_slot,
                                then_block: found_block,
                                else_block: miss_block,
                            },
                        );

                        ctx.current_block = found_block as usize;
                        op(
                            ctx,
                            HirOp::LoadLocal {
                                id: *with_slot,
                                span: decl.span,
                            },
                        );
                        op(
                            ctx,
                            HirOp::LoadLocal {
                                id: value_slot,
                                span: decl.span,
                            },
                        );
                        op(ctx, HirOp::Swap { span: decl.span });
                        op(
                            ctx,
                            HirOp::SetProp {
                                key: name.clone(),
                                span: decl.span,
                            },
                        );
                        op(ctx, HirOp::Pop { span: decl.span });
                        set_term(
                            ctx,
                            HirTerminator::Jump {
                                target: merge_block,
                            },
                        );

                        ctx.current_block = miss_block as usize;
                    }

                    op(
                        ctx,
                        HirOp::LoadLocal {
                            id: value_slot,
                            span: decl.span,
                        },
                    );
                    op(
                        ctx,
                        HirOp::StoreLocal {
                            id: slot,
                            span: decl.span,
                        },
                    );
                    if !ctx.allow_function_captures {
                        op(
                            ctx,
                            HirOp::LoadConst {
                                value: HirConst::Global("globalThis".to_string()),
                                span: decl.span,
                            },
                        );
                        op(
                            ctx,
                            HirOp::LoadLocal {
                                id: slot,
                                span: decl.span,
                            },
                        );
                        op(ctx, HirOp::Swap { span: decl.span });
                        op(
                            ctx,
                            HirOp::SetProp {
                                key: name.clone(),
                                span: decl.span,
                            },
                        );
                        op(ctx, HirOp::Pop { span: decl.span });
                    }
                    set_term(
                        ctx,
                        HirTerminator::Jump {
                            target: merge_block,
                        },
                    );
                    ctx.current_block = merge_block as usize;
                }
            }
        }
        crate::frontend::ast::Binding::ObjectPattern(props) => {
            let init = decl.init.as_ref().ok_or_else(|| {
                LowerError::Unsupported(
                    "object destructuring requires initializer".to_string(),
                    Some(decl.span),
                )
            })?;
            compile_expression(init, ctx)?;
            let src_slot = ctx.next_slot;
            ctx.next_slot += 1;
            ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                id: src_slot,
                span: decl.span,
            });
            let binding = Binding::ObjectPattern(props.clone());
            compile_binding_from_slot(
                &binding,
                src_slot,
                BindingStoreMode::Declare,
                "variable '{}' not in scope",
                decl.span,
                ctx,
            )?;
        }
        crate::frontend::ast::Binding::ArrayPattern(elems) => {
            let init = decl.init.as_ref().ok_or_else(|| {
                LowerError::Unsupported(
                    "array destructuring requires initializer".to_string(),
                    Some(decl.span),
                )
            })?;
            compile_expression(init, ctx)?;
            let src_slot = ctx.next_slot;
            ctx.next_slot += 1;
            ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                id: src_slot,
                span: decl.span,
            });
            let binding = Binding::ArrayPattern(elems.clone());
            compile_binding_from_slot(
                &binding,
                src_slot,
                BindingStoreMode::Declare,
                "variable '{}' not in scope",
                decl.span,
                ctx,
            )?;
        }
    }
    Ok(())
}

fn collect_hoisted_var_names_from_binding(binding: &Binding, out: &mut NameList) {
    for name in binding.names() {
        out.add(name);
    }
}

fn collect_hoisted_var_names_from_for_in_of_left(left: &ForInOfLeft, out: &mut NameList) {
    match left {
        ForInOfLeft::VarDecl(name) => out.add(name),
        ForInOfLeft::VarBinding(binding) => collect_hoisted_var_names_from_binding(binding, out),
        _ => {}
    }
}

fn collect_hoisted_var_names_from_statement(stmt: &Statement, out: &mut NameList) {
    match stmt {
        Statement::VarDecl(v) => {
            for decl in &v.declarations {
                collect_hoisted_var_names_from_binding(&decl.binding, out);
            }
        }
        Statement::Block(b) => {
            for nested in &b.body {
                collect_hoisted_var_names_from_statement(nested, out);
            }
        }
        Statement::Labeled(l) => collect_hoisted_var_names_from_statement(&l.body, out),
        Statement::If(i) => {
            collect_hoisted_var_names_from_statement(&i.then_branch, out);
            if let Some(else_branch) = &i.else_branch {
                collect_hoisted_var_names_from_statement(else_branch, out);
            }
        }
        Statement::With(w) => collect_hoisted_var_names_from_statement(&w.body, out),
        Statement::While(w) => collect_hoisted_var_names_from_statement(&w.body, out),
        Statement::DoWhile(d) => collect_hoisted_var_names_from_statement(&d.body, out),
        Statement::For(f) => {
            if let Some(init) = &f.init {
                collect_hoisted_var_names_from_statement(init, out);
            }
            collect_hoisted_var_names_from_statement(&f.body, out);
        }
        Statement::ForIn(f) => {
            collect_hoisted_var_names_from_for_in_of_left(&f.left, out);
            collect_hoisted_var_names_from_statement(&f.body, out);
        }
        Statement::ForOf(f) => {
            collect_hoisted_var_names_from_for_in_of_left(&f.left, out);
            collect_hoisted_var_names_from_statement(&f.body, out);
        }
        Statement::Try(t) => {
            collect_hoisted_var_names_from_statement(&t.body, out);
            if let Some(catch_body) = &t.catch_body {
                collect_hoisted_var_names_from_statement(catch_body, out);
            }
            if let Some(finally_body) = &t.finally_body {
                collect_hoisted_var_names_from_statement(finally_body, out);
            }
        }
        Statement::Switch(s) => {
            for case in &s.cases {
                for nested in &case.body {
                    collect_hoisted_var_names_from_statement(nested, out);
                }
            }
        }
        Statement::FunctionDecl(_) | Statement::ClassDecl(_) => {}
        _ => {}
    }
}

fn build_param_names_and_patterns(params: &[Param]) -> (Vec<String>, Vec<(String, Binding)>) {
    let mut param_names = Vec::new();
    let mut pattern_params = Vec::new();
    for (i, p) in params.iter().enumerate() {
        if let Some((synthetic, binding)) = p.as_binding(i) {
            param_names.push(synthetic.clone());
            pattern_params.push((synthetic, binding));
        } else {
            param_names.push(p.name().to_string());
        }
    }
    (param_names, pattern_params)
}

fn emit_default_param(
    param_slot: u32,
    default_expr: &Expression,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    let span = default_expr.span();
    let cond_slot = ctx.next_slot;
    ctx.next_slot += 1;
    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
        id: param_slot,
        span,
    });
    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
        value: HirConst::Undefined,
        span,
    });
    ctx.blocks[ctx.current_block]
        .ops
        .push(HirOp::StrictEq { span });
    ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
        id: cond_slot,
        span,
    });
    let default_block_id = ctx.blocks.len() as HirBlockId;
    ctx.blocks.push(HirBlock {
        id: default_block_id,
        ops: Vec::new(),
        terminator: HirTerminator::Jump { target: 0 },
    });
    let continue_block_id = ctx.blocks.len() as HirBlockId;
    ctx.blocks.push(HirBlock {
        id: continue_block_id,
        ops: Vec::new(),
        terminator: HirTerminator::Jump { target: 0 },
    });
    ctx.blocks[ctx.current_block].terminator = HirTerminator::Branch {
        cond: cond_slot,
        then_block: default_block_id,
        else_block: continue_block_id,
    };
    ctx.current_block = default_block_id as usize;
    compile_expression(default_expr, ctx)?;
    ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
        id: param_slot,
        span,
    });
    ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump {
        target: continue_block_id,
    };
    ctx.current_block = continue_block_id as usize;
    Ok(())
}

fn emit_param_preamble(
    params: &[Param],
    param_names: &[String],
    pattern_params: &[(String, Binding)],
    span: Span,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    ctx.arguments_parameter = param_names.iter().any(|name| name == "arguments");
    for (idx, param) in params.iter().enumerate() {
        match param {
            Param::Default(_, default_expr)
            | Param::ObjectPatternDefault(_, default_expr)
            | Param::ArrayPatternDefault(_, default_expr) => {
                let param_slot = ctx.locals[&param_names[idx]];
                ctx.pending_params = param_names[idx..].to_vec();
                ctx.all_params = param_names.to_vec();
                let emitted = emit_default_param(param_slot, default_expr, ctx);
                ctx.pending_params.clear();
                ctx.all_params.clear();
                emitted?;
            }
            _ => {}
        }
        // A pattern binds before the next parameter's default value runs.
        let Some((synthetic_name, binding)) = pattern_params.iter().find(|(name, _)| *name == param_names[idx]) else { continue };
        let source_slot = ctx.locals[synthetic_name];
        compile_binding_from_slot(
            binding,
            source_slot,
            BindingStoreMode::Declare,
            "pattern param binding",
            span,
            ctx,
        )?;
    }
    Ok(())
}

/// Reads a dropped body again, for a function that cannot wait.
fn read_again(later: &crate::frontend::later::LaterBody, source: &Option<Rc<str>>, span: Span) -> Result<FunctionExprData, LowerError> {
    let text = source.clone().ok_or_else(|| LowerError::Unsupported("a function without its text".to_string(), Some(span)))?;
    crate::frontend::Parser::again(text, &later.text).map_err(|error| LowerError::Unsupported(error.message, Some(span)))
}

/// What stands for a function until its first call. Of the names it uses, those of the
/// functions around it are captured; its code will find nothing else of them.
fn later_function(
    later: &crate::frontend::later::LaterBody,
    params: &[Param],
    span: Span,
    source: &Option<Rc<str>>,
    outer: &OuterNames,
    inherited_strict: bool,
    declared: bool,
) -> HirFunction {
    let aliases = outer.aliases();
    let mut captured: Vec<String> = Vec::new();
    for name in &later.free {
        let slot_name = aliases.get(&**name).map_or(&**name, String::as_str);
        if outer.contains(slot_name) && !captured.iter().any(|known| known == slot_name) {
            captured.push(slot_name.to_string());
        }
    }
    let flags: Box<[(crate::runtime::JsStr, u8)]> = captured
        .iter()
        .filter_map(|name| Some((crate::runtime::heap::shapes::name(name), outer.flags_of(name))).filter(|(_, bits)| *bits != 0))
        .collect();
    let text = later.text;
    let place = (span.start.byte_offset, span.end.byte_offset);
    let chunk = super::BytecodeChunk {
        captured_names: captured.iter().map(|name| crate::runtime::heap::shapes::name(name)).collect(),
        is_generator: text.is_generator,
        is_async: text.is_async,
        is_strict: inherited_strict || later.strict,
        length: expected_argument_count(params),
        source_span: Some(super::bytecode::FunctionSource { start: place.0, end: place.1, text: source.clone(), native: false }),
        later: Some(Box::new(super::bytecode::LaterCode { text, declared, names_itself: false, flags, made: Default::default() })),
        ..Default::default()
    };
    HirFunction {
        captured_names: captured,
        is_generator: text.is_generator,
        is_async: text.is_async,
        is_strict: chunk.is_strict,
        length: chunk.length,
        source_span: Some(place),
        source_text: source.clone(),
        sealed: Some(Box::new(chunk)),
        blocks: Vec::new(),
        ..hir_placeholder()
    }
}

/// In code made on its own, functions have numbers from here: the first is the function itself.
pub(crate) const LATER_BASE: u32 = 1 << 30;

/// The code of a function that waited for its first call, then that of the functions in it.
pub(crate) fn compile_later(chunk: &super::BytecodeChunk) -> Result<Vec<HirFunction>, LowerError> {
    let lost = || LowerError::Unsupported("a function without its text".to_string(), None);
    let later = chunk.later.as_ref().ok_or_else(lost)?;
    let source = chunk.source_span.as_ref().and_then(|source| source.text.clone()).ok_or_else(lost)?;
    let mut again = crate::frontend::Parser::again(source, &later.text).map_err(|error| LowerError::Unsupported(error.message, error.span))?;
    // A script's own declarations are assignments of such expressions.
    again.inferred_name = !later.names_itself;
    // What it captures is all it sees of the functions around it.
    let mut names = HashSet::default();
    let mut aliases = HashMap::default();
    for name in &chunk.captured_names {
        let source_name = name.split('@').next().unwrap_or(name);
        names.extend([name.to_string(), source_name.to_string()]);
        if source_name != &**name {
            aliases.insert(source_name.to_string(), name.to_string());
        }
    }
    let flags = Flags::from_pairs(later.flags.iter().map(|(name, bits)| (name.as_str(), *bits)));
    let outer = OuterNames::default().extended(VisibleSnapshot { names: Rc::new(names), aliases: Rc::new(aliases), flags });
    let (no_names, no_expressions) = (HashMap::default(), HashMap::default());
    let mut functions = vec![hir_placeholder()];
    let mut made = if later.declared {
        let function = FunctionDeclStmt {
            id: again.id,
            span: again.span,
            name: again.name.unwrap_or_default(),
            params: again.params,
            body: again.body,
            is_generator: again.is_generator,
            is_async: again.is_async,
            contains_arrow: again.contains_arrow,
            has_eval: again.has_eval,
            source: again.source,
            annex_b: false,
        };
        compile_function(&function, LATER_BASE, false, &no_names, &no_expressions, Some(&mut functions), LATER_BASE, Some(outer), None, chunk.is_strict)?
    } else {
        compile_function_expr_to_hir(
            &again, &no_names, &no_expressions, Some(&mut functions), LATER_BASE, Some(outer), None, chunk.is_strict, Some(LATER_BASE), false, None,
        )?
    };
    // Closures exist already with exactly these variables, in this order.
    for name in &made.captured_names {
        if !chunk.captured_names.iter().any(|known| **known == **name) {
            return Err(LowerError::Unsupported(format!("'{name}' was not expected to be captured"), Some(again_span(&made))));
        }
    }
    for name in &chunk.captured_names {
        if !made.captured_names.iter().any(|known| **known == **name) && !made.named_locals.iter().any(|(known, _)| **known == **name) {
            made.named_locals.push((name.to_string(), made.num_locals));
            made.num_locals += 1;
        }
    }
    made.named_locals.sort_unstable();
    made.captured_names = chunk.captured_names.iter().map(|name| name.to_string()).collect();
    functions[0] = made.seal();
    Ok(functions)
}

fn again_span(function: &HirFunction) -> Span {
    let start = crate::diagnostics::Position { byte_offset: function.source_span.map_or(0, |span| span.0), ..crate::diagnostics::Position::start() };
    Span::point(start)
}

fn compile_function(
    f: &FunctionDeclStmt,
    self_function_index: u32,
    use_local_function_name_binding: bool,
    func_index: &HashMap<String, u32>,
    func_expr_map: &HashMap<NodeId, u32>,
    functions: Option<&mut Vec<HirFunction>>,
    functions_base: u32,
    outer_binding_names: Option<OuterNames>,
    outer_with_binding_names: Option<Vec<String>>,
    inherited_strict: bool,
) -> Result<HirFunction, LowerError> {
    if let Statement::Later(later) = &*f.body {
        let outer = outer_binding_names.unwrap_or_default();
        let with_names = outer_with_binding_names.unwrap_or_default();
        // Its own name is the variable around it, which the later code finds by capturing it.
        if functions.is_some() && with_names.is_empty() && (!use_local_function_name_binding || outer.contains(&f.name)) {
            return Ok(HirFunction {
                name: Some(f.name.clone()),
                ..later_function(later, &f.params, f.span, &f.source, &outer, inherited_strict, true)
            });
        }
        let again = read_again(later, &f.source, f.span)?;
        let whole = FunctionDeclStmt { body: again.body, params: again.params, ..f.clone() };
        return compile_function(
            &whole, self_function_index, use_local_function_name_binding, func_index, func_expr_map, functions, functions_base,
            Some(outer), Some(with_names), inherited_strict,
        );
    }
    let span = f.span;
    let function_is_strict = inherited_strict
        || match f.body.as_ref() {
            Statement::Block(block_statement) => block_is_strict_body(&block_statement.body),
            _ => false,
        };
    let has_simple_parameter_list = f
        .params
        .iter()
        .all(|param| matches!(param, Param::Ident(_)));
    let mut ctx = LowerCtx {
        blocks: vec![HirBlock {
            id: 0,
            ops: Vec::new(),
            terminator: HirTerminator::Return { span },
        }],
        current_block: 0,
        locals: Locals::default(),
        function_body: false,
        iteration_bindings: None,
        async_generator: false,
        static_home: false,
        next_static_home: false,
        next_is_arrow: false,
        field_inits: None,
        is_arrow: false,
        chain_spine: None,
        target: None,
        chain_end_now: None,
        with_object_slots: Vec::new(),
        publishes_classes: false,
        self_name: None,
        next_slot: 0,
        return_span: span,
        func_index,
        block_func_index: None,
        func_expr_map,
        functions,
        functions_base,
        loop_stack: Vec::new(),
        switch_break_stack: Vec::new(),
        construct_exits: Vec::new(),
        finally_frames: Vec::new(),
        exception_regions: Vec::new(),
        current_loop_label: None,
        label_map: HashMap::default(),
        label_alias: HashMap::default(),
        update_old: None,
        allow_function_captures: true,
        captured_names: Vec::new(),
        outer_binding_names: outer_binding_names.unwrap_or_default(),
        with_binding_names: outer_with_binding_names.unwrap_or_default(),
        inherited_with_slot_count: 0,
        strict: function_is_strict,
        super_name: SUPER_NAME.to_string(),
        scalars: HashMap::default(),
        needs_init: HashSet::default(),
        head_names: Vec::new(),
        pinned: HashSet::default(),
        pending_params: Vec::new(),
        all_params: Vec::new(),
        arguments_parameter: false,
        derived_ctor: false,
        derived_exits: Vec::new(),
        derived_value: None,
        completion: None,
        typeof_probe: false,
        eval_wrapper: false,
        mapped_params: Vec::new(),
        in_field_value: false,
        body_lexical: Vec::new(),
        block_functions: false,
        in_block: false,
        annex_b: HashSet::default(),
        plain_block: false,
        wrapped_switch: None,
        global_code: false,
    };
    inherit_outer_aliases(&mut ctx);

    let (param_names, pattern_params) = build_param_names_and_patterns(&f.params);
    let rest_param_index = f.params.iter().position(|p| p.is_rest()).map(|i| i as u32);
    for name in &param_names {
        ctx.locals.insert(name.clone(), ctx.next_slot);
        ctx.next_slot += 1;
    }
    if !COMPLETION_WRAPPERS.contains(&f.name.as_str()) && !ctx.locals.contains_key("arguments") && may_use_arguments(&f.source, f.span) {
        ctx.locals.insert("arguments".to_string(), ctx.next_slot);
        ctx.next_slot += 1;
        ctx.mapped_params = mapped_params(&param_names, has_simple_parameter_list, function_is_strict, &f.source, f.span, &ctx);
    }
    // A declaration's name belongs to the enclosing scope: when that scope is
    // visible, capture it, so the name is the very object `new` was called on.
    if use_local_function_name_binding && !ctx.outer_binding_names.contains(&f.name) {
        let function_name_slot = ctx.locals.slot_or_next(&f.name, &mut ctx.next_slot);
        ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
            value: HirConst::Function(self_function_index),
            span,
        });
        ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
            id: function_name_slot,
            span,
        });
    }
    if let Statement::Block(block) = f.body.as_ref() {
        ctx.body_lexical = lexical_bindings_of(&block.body).into_iter().map(|(name, _)| name).collect();
    }
    if f.name == EVAL_WRAPPER {
        bind_caller_this(&mut ctx, span);
        bind_caller_super(&mut ctx, span);
    } else {
        bind_this_for_arrows(&mut ctx, span, f.contains_arrow || f.has_eval);
        bind_new_target_for_arrows(&mut ctx, span, (f.contains_arrow || f.has_eval) && !is_script_wrapper(f));
    }
    let mut hoisted_var_names = NameList::default();
    collect_hoisted_var_names_from_statement(&f.body, &mut hoisted_var_names);
    ctx.global_code = f.name == "__liora_script__";
    // Closures in the parameters do not see what the body declares.
    let body_after_parameters = !has_simple_parameter_list;
    if !body_after_parameters {
        for hoisted_var_name in &hoisted_var_names.names {
            ctx.locals.slot_or_next(hoisted_var_name, &mut ctx.next_slot);
        }
        declare_block_functions(&f.body, &param_names, &mut ctx);
    }
    for with_binding_name in ctx.with_binding_names.clone() {
        if let Some(slot) = get_or_alloc_capture_slot(&mut ctx, &with_binding_name) {
            ctx.with_object_slots.push(slot);
        }
    }
    ctx.inherited_with_slot_count = ctx.with_object_slots.len();
    if !COMPLETION_WRAPPERS.contains(&f.name.as_str()) {
        if f.has_eval {
            capture_for_eval(&mut ctx);
        }
        declare_eval_env(f.has_eval, span, function_is_strict, &mut ctx);
    }
    emit_param_preamble(&f.params, &param_names, &pattern_params, span, &mut ctx)?;
    if body_after_parameters {
        for hoisted_var_name in &hoisted_var_names.names {
            let arguments_object = hoisted_var_name == "arguments" && ctx.locals.contains_key("arguments");
            if param_names.contains(hoisted_var_name) || arguments_object {
                let (from, to) = (ctx.locals[hoisted_var_name.as_str()], ctx.next_slot);
                ctx.next_slot += 1;
                op(&mut ctx, HirOp::LoadLocal { id: from, span });
                op(&mut ctx, HirOp::StoreLocal { id: to, span });
                ctx.locals.push_scope();
                ctx.locals.bind_scoped(hoisted_var_name, to);
            } else {
                ctx.locals.slot_or_next(hoisted_var_name, &mut ctx.next_slot);
            }
        }
        declare_block_functions(&f.body, &param_names, &mut ctx);
    }
    if f.is_generator && !has_simple_parameter_list {
        ctx.blocks[ctx.current_block].ops.push(HirOp::MakeGenerator { span });
    }

    ctx.async_generator = f.is_async && f.is_generator;
    ctx.function_body = true;
    if COMPLETION_WRAPPERS.contains(&f.name.as_str()) {
        let slot = alloc_slot(&mut ctx);
        op(&mut ctx, HirOp::LoadConst { value: HirConst::Undefined, span });
        op(&mut ctx, HirOp::StoreLocal { id: slot, span });
        ctx.completion = Some(slot);
    }
    let ended = compile_statement(&f.body, &mut ctx)?;
    if let Some(slot) = ctx.completion
        && !ended
    {
        op(&mut ctx, HirOp::LoadLocal { id: slot, span });
    }

    ctx.blocks[ctx.current_block].terminator = terminator_for_exit(&ctx);
    settle_declarations(&mut ctx.blocks, &ctx.needs_init);

    Ok(HirFunction {
        name: Some(f.name.clone()),
        params: param_names,
        is_strict: function_is_strict,
        source_span: Some((span.start.byte_offset as u32, span.end.byte_offset as u32)),
        source_text: f.source.clone(),
        has_simple_parameter_list,
        num_locals: ctx.next_slot,
        named_locals: named_locals_from_map(&ctx.locals.slots),
        captured_names: ctx.captured_names,
        rest_param_index,
        entry_block: 0,
        blocks: ctx.blocks,
        exception_regions: ctx.exception_regions,
        is_generator: f.is_generator,
        is_async: f.is_async,
        length: expected_argument_count(&f.params),
        no_construct: false,
        derived_constructor: false,
        class_constructor: false,
        given_name: None,
        sealed: None,
        calls_by_index: false,
    })
}

/// Function code: the functions declared in blocks are the blocks'; in sloppy code those a `var`
/// could replace also get the function's `var` of their name.
fn declare_block_functions(body: &Statement, params: &[String], ctx: &mut LowerCtx<'_>) {
    ctx.block_functions = true;
    if ctx.strict || ctx.global_code || declares_into_eval_env(body) {
        return;
    }
    for (name, id) in annex_b::functions(body) {
        if params.contains(&name) {
            continue;
        }
        ctx.locals.slot_or_next(&name, &mut ctx.next_slot);
        ctx.annex_b.insert(id);
    }
}

/// Eval code that runs in the variable object of its caller: what it declares goes there, not to variables of its own.
fn declares_into_eval_env(body: &Statement) -> bool {
    let Statement::Block(block) = body else { return false };
    matches!(block.body.first(), Some(Statement::With(with)) if matches!(with.object.as_ref(), Expression::Identifier(id) if id.name == EVAL_ENV_NAME))
}

fn wrap_annex_b_function_clause(stmt: &Statement, strict: bool) -> Option<Statement> {
    if strict {
        return None;
    }
    if matches!(stmt, Statement::FunctionDecl(_)) {
        return Some(Statement::Block(BlockStmt {
            id: NodeId(0),
            span: stmt.span(),
            body: vec![stmt.clone()],
        }));
    }
    None
}

/// Holds what a `switch` with lexical bindings in its cases takes apart: its expression is not in their scope.
const SWITCH_VALUE_PREFIX: &str = "%switch";

fn compile_statement(stmt: &Statement, ctx: &mut LowerCtx<'_>) -> Result<bool, LowerError> {
    if crate::runtime::stack::is_low() {
        return Err(LowerError::Unsupported("statement nests too deeply".to_string(), Some(stmt.span())));
    }
    if ctx.completion.is_some()
        && !matches!(stmt, Statement::Try(TryStmt { catch_param: Some(param), .. }) if param == "%caught")
        && matches!(stmt, Statement::If(_) | Statement::While(_) | Statement::DoWhile(_) | Statement::For(_) | Statement::ForIn(_) | Statement::ForOf(_) | Statement::Switch(_) | Statement::Try(_) | Statement::With(_))
    {
        reset_completion(stmt.span(), ctx);
    }
    if let Statement::Switch(switch) = stmt {
        if ctx.wrapped_switch == Some(switch.id) {
            ctx.wrapped_switch = None;
        } else if ctx.block_functions && switch.cases.iter().any(|case| case.body.iter().any(|statement| block_function(statement).is_some())) {
            let mut body: Vec<Statement> = switch.cases.iter().flat_map(|case| case.body.iter()).filter(|statement| block_function(statement).is_some()).cloned().collect();
            body.push(stmt.clone());
            ctx.wrapped_switch = Some(switch.id);
            return compile_statement(&Statement::Block(BlockStmt { id: NodeId(0), span: switch.span, body }), ctx);
        }
    }
    let head_names = loop_head_lexical_names(stmt);
    let switch_names: Vec<(String, bool)> = match stmt {
        Statement::Switch(s) => s.cases.iter().flat_map(|case| lexical_bindings_of(&case.body)).collect(),
        _ => Vec::new(),
    };
    if head_names.is_empty() && switch_names.is_empty() {
        return compile_statement_in_scope(stmt, ctx);
    }
    if let Statement::Switch(switch) = stmt
        && !matches!(switch.discriminant.as_ref(), Expression::Identifier(id) if id.name.starts_with(SWITCH_VALUE_PREFIX))
    {
        compile_expression(&switch.discriminant, ctx)?;
        let slot = alloc_slot(ctx);
        op(ctx, HirOp::StoreLocal { id: slot, span: switch.span });
        let name = format!("{SWITCH_VALUE_PREFIX}{slot}");
        ctx.locals.insert(name.clone(), slot);
        let mut held = switch.clone();
        held.discriminant = Box::new(Expression::Identifier(IdentifierExpr { id: NodeId(u32::MAX), span: switch.span, name }));
        return compile_statement(&Statement::Switch(held), ctx);
    }
    ctx.locals.push_scope();
    let mut slots = Vec::new();
    let head_const = matches!(stmt, Statement::ForIn(ForInStmt { left: ForInOfLeft::ConstDecl(_) | ForInOfLeft::ConstBinding(_), .. }) | Statement::ForOf(ForOfStmt { left: ForInOfLeft::ConstDecl(_) | ForInOfLeft::ConstBinding(_), .. }))
        || matches!(stmt, Statement::For(f) if matches!(f.init.as_deref(), Some(Statement::ConstDecl(_))));
    let declared = head_names.iter().map(|name| (name, head_const, false)).chain(switch_names.iter().map(|(name, is_const)| (name, *is_const, true)));
    let span = stmt.span();
    for (name, is_const, pinned) in declared {
        let slot = ctx.locals.declare_scoped(name, &mut ctx.next_slot);
        note_lexical(name, is_const, ctx);
        if pinned {
            let slot_name = ctx.locals.resolve(name).to_string();
            ctx.pinned.insert(slot_name);
        }
        op(ctx, HirOp::Declare { slot, start: Start::Uninitialized, span });
        slots.push(slot);
    }
    slots.truncate(head_names.len());
    if !head_names.is_empty() {
        ctx.iteration_bindings = Some(slots);
        ctx.head_names = head_names;
    }
    let result = compile_statement_in_scope(stmt, ctx);
    ctx.iteration_bindings = None;
    ctx.locals.pop_scope();
    result
}

/// The innermost label of a label set whose statement is a loop.
fn loop_label_of_set(body: &Statement) -> Option<String> {
    let Statement::Labeled(inner) = body else { return None };
    match inner.body.as_ref() {
        Statement::For(_) | Statement::While(_) | Statement::DoWhile(_) | Statement::ForIn(_) | Statement::ForOf(_) => Some(inner.label.clone()),
        other => loop_label_of_set(other),
    }
}

fn compile_statement_in_scope(stmt: &Statement, ctx: &mut LowerCtx<'_>) -> Result<bool, LowerError> {
    match stmt {
        Statement::Labeled(l) => {
            if let Some(wrapped_body) = wrap_annex_b_function_clause(&l.body, ctx.strict) {
                ctx.plain_block = true;
                return compile_statement(&wrapped_body, ctx);
            }
            if let Some(inner) = loop_label_of_set(&l.body) {
                ctx.label_alias.insert(l.label.clone(), inner);
                let hit = compile_statement(&l.body, ctx);
                ctx.label_alias.remove(&l.label);
                return hit;
            }
            let is_loop = matches!(
                l.body.as_ref(),
                Statement::For(_)
                    | Statement::While(_)
                    | Statement::DoWhile(_)
                    | Statement::ForIn(_)
                    | Statement::ForOf(_)
            );
            let is_switch = matches!(l.body.as_ref(), Statement::Switch(_));
            if is_loop || is_switch {
                ctx.current_loop_label = Some(l.label.clone());
            } else {
                let exit_id = ctx.blocks.len() as HirBlockId;
                ctx.blocks.push(HirBlock {
                    id: exit_id,
                    ops: Vec::new(),
                    terminator: HirTerminator::Return { span: l.span },
                });
                let previous = ctx.label_map.insert(l.label.clone(), (exit_id, exit_id));
                ctx.construct_exits.push(exit_id);
                let hit = compile_statement(&l.body, ctx);
                ctx.construct_exits.pop();
                let hit = hit?;
                if !hit {
                    ctx.blocks[ctx.current_block].terminator =
                        HirTerminator::Jump { target: exit_id };
                } else {
                    ctx.blocks[ctx.current_block].terminator = terminator_for_exit(ctx);
                }
                if let Some(previous) = previous {
                    ctx.label_map.insert(l.label.clone(), previous);
                } else {
                    ctx.label_map.remove(&l.label);
                }
                ctx.current_block = exit_id as usize;
                return Ok(false);
            }
            let hit = compile_statement(&l.body, ctx)?;
            if is_loop || is_switch {
                ctx.current_loop_label = None;
            }
            return Ok(hit);
        }
        Statement::Block(b) if b.id == BASE_FIELD_INITS => return Ok(false),
        Statement::Block(b) if b.id == FIELD_INITS => {
            ctx.field_inits = Some(std::rc::Rc::new(b.body.clone()));
            return Ok(false);
        }
        Statement::Block(b) => {
            if std::mem::take(&mut ctx.function_body) {
                for (name, is_const) in lexical_bindings_of(&b.body) {
                    let slot = ctx.locals.slot_or_next(&name, &mut ctx.next_slot);
                    note_lexical(&name, is_const, ctx);
                    op(ctx, HirOp::Declare { slot, start: Start::Uninitialized, span: b.span });
                }
                return compile_block(b, ctx);
            }
            ctx.locals.push_scope();
            let mut slots = Vec::new();
            for (name, is_const) in lexical_bindings_of(&b.body) {
                slots.push(ctx.locals.declare_scoped(&name, &mut ctx.next_slot));
                note_lexical(&name, is_const, ctx);
            }
            // Entering the block again (a loop) makes its bindings anew.
            renew_bindings(&slots, b.span, ctx);
            for &slot in &slots {
                op(ctx, HirOp::Declare { slot, start: Start::Entry, span: b.span });
            }
            ctx.in_block = !std::mem::take(&mut ctx.plain_block);
            let result = compile_block(b, ctx);
            ctx.in_block = false;
            ctx.locals.pop_scope();
            return result;
        }
        Statement::Return(r) => {
            ctx.return_span = r.span;
            if !ctx.finally_frames.is_empty() {
                // The value waits in a slot while the `finally` blocks run.
                match r.argument {
                    Some(ref expr) => compile_expression(expr, ctx)?,
                    None => op(ctx, HirOp::LoadConst { value: HirConst::Undefined, span: r.span }),
                }
                let slot = finally_return_slot(ctx);
                op(ctx, HirOp::StoreLocal { id: slot, span: r.span });
                route_through_finally(ctx, ExitKind::Return, 0, 0, r.span);
                return Ok(true);
            }
            if ctx.derived_ctor && let Some(this) = this_slot(ctx) {
                match r.argument {
                    Some(ref expr) => compile_expression(expr, ctx)?,
                    None => op(ctx, HirOp::LoadConst { value: HirConst::Undefined, span: r.span }),
                }
                let slot = match ctx.derived_value {
                    Some((slot, _)) => slot,
                    None => {
                        let slot = alloc_slot(ctx);
                        ctx.derived_value = Some((slot, this));
                        slot
                    }
                };
                op(ctx, HirOp::StoreLocal { id: slot, span: r.span });
                ctx.derived_exits.push(ctx.current_block);
                ctx.blocks[ctx.current_block].terminator = HirTerminator::Return { span: r.span };
                return Ok(true);
            }
            if let Some(ref expr) = r.argument {
                compile_expression(expr, ctx)?;
            }
            ctx.blocks[ctx.current_block].terminator = HirTerminator::Return { span: r.span };
            return Ok(true);
        }
        _ => {}
    }
    compile_statement_rest(stmt, ctx)
}

fn compile_block(b: &BlockStmt, ctx: &mut LowerCtx<'_>) -> Result<bool, LowerError> {
    let scoped_functions = ctx.block_functions && std::mem::take(&mut ctx.in_block);
    {
        {
            // Only a block that declares functions needs its own name map; others use the enclosing one.
            let has_fn_decls = b.body.iter().any(|s| block_function(s).is_some());
            let mut block_func_index: HashMap<String, u32> =
                if has_fn_decls { get_func_index(ctx).clone() } else { HashMap::default() };
            let mut hit_return = false;
            let mut taken_functions = ctx.functions.take();
            let mut preallocated_block_functions: Vec<(&FunctionDeclStmt, u32, Option<usize>)> =
                Vec::new();

            // The block's lexical bindings exist before its hoisted functions
            // are compiled, so those functions can close over them.
            let mut lexical_names = NameList::default();
            for statement in &b.body {
                match statement {
                    Statement::LetDecl(LetDeclStmt { declarations, .. })
                    | Statement::ConstDecl(ConstDeclStmt { declarations, .. }) => {
                        for declaration in declarations {
                            collect_hoisted_var_names_from_binding(&declaration.binding, &mut lexical_names);
                        }
                    }
                    Statement::ClassDecl(class) => lexical_names.add(&class.name),
                    _ => {}
                }
            }
            for name in lexical_names.names {
                ctx.locals.slot_or_next(&name, &mut ctx.next_slot);
            }

            for statement in &b.body {
                if let Some(nested_function) = block_function(statement) {
                    let mut placeholder_index = None;
                    let function_index = if let Some(functions) = taken_functions.as_mut() {
                        let allocated_placeholder_index = functions.len();
                        let allocated_function_index =
                            ctx.functions_base + allocated_placeholder_index as u32;
                        functions.push(hir_placeholder());
                        placeholder_index = Some(allocated_placeholder_index);
                        allocated_function_index
                    } else if let Some(mapped_function_index) =
                        ctx.func_expr_map.get(&nested_function.id)
                    {
                        *mapped_function_index
                    } else {
                        return Err(LowerError::Unsupported(
                            format!(
                                "function declaration '{}' is not in function index map",
                                nested_function.name
                            ),
                            Some(nested_function.span),
                        ));
                    };

                    block_func_index.insert(nested_function.name.clone(), function_index);
                    if scoped_functions {
                        if !preallocated_block_functions.iter().any(|(earlier, _, _)| earlier.name == nested_function.name) {
                            ctx.locals.declare_scoped(&nested_function.name, &mut ctx.next_slot);
                        }
                    } else {
                        ctx.locals.slot_or_next(&nested_function.name, &mut ctx.next_slot);
                    }
                    preallocated_block_functions.push((
                        nested_function,
                        function_index,
                        placeholder_index,
                    ));
                }
            }

            for (nested, function_index, placeholder_index) in &preallocated_block_functions {
                if let Some(placeholder_index) = placeholder_index {
                    let outer_binding_names = visible_outer_binding_names(ctx);
                    if let Some(functions) = taken_functions.as_mut() {
                        let hir = compile_function(
                            nested,
                            *function_index,
                            true,
                            &block_func_index,
                            ctx.func_expr_map,
                            Some(functions),
                            ctx.functions_base,
                            Some(outer_binding_names),
                            Some(ctx.with_binding_names.clone()),
                            ctx.strict,
                        )?;
                        let nested_captures: Vec<String> = hir.captured_names.clone();
                        functions[*placeholder_index] = hir.seal();
                        for captured in &nested_captures {
                            if !ctx.locals.contains_key(captured) {
                                get_or_alloc_capture_slot(ctx, captured);
                            }
                        }
                        note_closure(&nested_captures, ctx);
                    }
                }

                let slot = ctx.locals[&nested.name];
                ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
                    value: HirConst::Function(*function_index),
                    span: nested.span,
                });
                ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                    id: slot,
                    span: nested.span,
                });
            }

            let prev_block_index = if has_fn_decls {
                Some(std::mem::replace(&mut ctx.block_func_index, Some(block_func_index.clone())))
            } else {
                None
            };
            let replaceable = if ctx.allow_function_captures && ctx.with_object_slots.is_empty() {
                super::scalar::replaceable(&b.body)
            } else {
                Vec::new()
            };
            let mut replaced = Vec::new();
            for (index, s) in b.body.iter().enumerate() {
                if let Some(declared) = block_function(s) {
                    if scoped_functions {
                        copy_block_function(declared, ctx);
                    }
                    continue;
                }
                let previous_functions = ctx.functions.take();
                ctx.functions = taken_functions;
                let compiled = match replaceable.contains(&index).then(|| super::scalar::declaration(s)).flatten() {
                    Some((name, literal)) => compile_replaced_object(name, literal, &mut replaced, ctx).map(|()| false),
                    None => compile_statement(s, ctx),
                };
                taken_functions = ctx.functions.take();
                ctx.functions = previous_functions;
                hit_return = compiled? || hit_return;
                if hit_return {
                    break;
                }
            }
            finish_replaced_objects(&replaced, ctx)?;
            if let Some(prev) = prev_block_index {
                ctx.block_func_index = prev;
            }
            ctx.functions = taken_functions;
            Ok(hit_return)
        }
    }
}

/// The function a statement of a block declares, labelled or not.
fn block_function(statement: &Statement) -> Option<&FunctionDeclStmt> {
    match statement {
        Statement::FunctionDecl(function) => Some(function),
        Statement::Labeled(labeled) => block_function(&labeled.body),
        _ => None,
    }
}

/// A function declared in a block, when evaluated, also assigns the `var` of its name (B.3.3).
fn copy_block_function(declared: &FunctionDeclStmt, ctx: &mut LowerCtx<'_>) {
    let span = declared.span;
    if ctx.annex_b.contains(&declared.id)
        && let (Some(&inner), Some(&outer)) = (ctx.locals.get(&declared.name), ctx.locals.slots.get(declared.name.as_str()))
        && inner != outer
    {
        op(ctx, HirOp::LoadLocal { id: inner, span });
        op(ctx, HirOp::StoreLocal { id: outer, span });
    } else if declared.annex_b
        && ctx.completion.is_some()
        && !ctx.with_object_slots.is_empty()
        && (0..ctx.with_object_slots.len()).all(|index| is_env_binding(ctx, index))
        && let Some(&inner) = ctx.locals.get(&declared.name)
    {
        let hidden = format!("%annexb{inner}");
        let value = alloc_slot(ctx);
        op(ctx, HirOp::LoadLocal { id: inner, span });
        op(ctx, HirOp::StoreLocal { id: value, span });
        ctx.locals.insert(hidden.clone(), value);
        let id = IdentifierExpr { id: NodeId(1 << 31), span, name: declared.name.clone() };
        let right = Expression::Identifier(IdentifierExpr { id: NodeId(1 << 31), span, name: hidden });
        let assign = AssignExpr { id: NodeId(1 << 31), span, left: Box::new(Expression::Identifier(id.clone())), right: Box::new(right) };
        let hidden_scopes: Vec<(usize, String)> = ctx.locals.scopes.iter_mut().enumerate().filter_map(|(index, scope)| scope.remove(&declared.name).map(|scoped| (index, scoped))).collect();
        ctx.locals.refresh(&declared.name);
        let r = compile_identifier_assignment_with(&assign, &id, ctx);
        for (index, scoped) in hidden_scopes {
            ctx.locals.scopes[index].insert(declared.name.clone(), scoped);
        }
        ctx.locals.refresh(&declared.name);
        if r.is_ok() {
            op(ctx, HirOp::Pop { span });
        }
    } else if declared.annex_b
        && ctx.global_code
        && let Some(&inner) = ctx.locals.get(&declared.name)
    {
        op(ctx, HirOp::LoadLocal { id: inner, span });
        op(ctx, HirOp::GlobalTarget { key: declared.name.clone(), mode: GlobalMode::Copy, span });
        op(ctx, HirOp::SetProp { key: declared.name.clone(), span });
        op(ctx, HirOp::Pop { span });
    }
}

/// Compiles `let name = { ... }` for an object nothing else sees: each value goes to a slot of
/// its own, in the order the literal evaluates them.
fn compile_replaced_object(
    name: &str,
    literal: &ObjectLiteralExpr,
    replaced: &mut Vec<u32>,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    let object = ctx.locals.get(name).copied().ok_or_else(|| LowerError::Unsupported(format!("variable '{name}' not in scope"), Some(literal.span)))?;
    let mut slots = Vec::new();
    for property in &literal.properties {
        let ObjectPropertyOrSpread::Property(ObjectProperty { key: ObjectPropertyKey::Static(key), value, .. }) = property else {
            return Err(LowerError::Unsupported("a replaced object with a computed key".to_string(), Some(literal.span)));
        };
        compile_expression(value, ctx)?;
        let slot = alloc_slot(ctx);
        op(ctx, HirOp::StoreLocal { id: slot, span: literal.span });
        slots.push((key.clone(), slot));
    }
    ctx.scalars.insert(object, slots);
    replaced.push(object);
    Ok(())
}

/// A replaced object has no value to load: finding one read means the analysis was wrong.
fn finish_replaced_objects(replaced: &[u32], ctx: &mut LowerCtx<'_>) -> Result<(), LowerError> {
    for object in replaced {
        ctx.scalars.remove(object);
        let read = ctx.blocks.iter().flat_map(|block| &block.ops).any(|o| matches!(o, HirOp::LoadLocal { id, .. } if id == object));
        if read {
            return Err(LowerError::Unsupported("a replaced object is read as a whole".to_string(), None));
        }
    }
    Ok(())
}

/// The slot standing for `name.key` when `name` is a replaced object.
fn scalar_slot(member: &MemberExpr, ctx: &LowerCtx<'_>) -> Option<u32> {
    if ctx.scalars.is_empty() {
        return None;
    }
    let (object, key) = super::scalar::plain_member(member)?;
    let slots = ctx.scalars.get(ctx.locals.get(&object.name)?)?;
    slots.iter().find(|(name, _)| name == key).map(|&(_, slot)| slot)
}

fn compile_statement_rest(stmt: &Statement, ctx: &mut LowerCtx<'_>) -> Result<bool, LowerError> {
    match stmt {
        Statement::Later(later) => return Err(LowerError::Unsupported("a function without its body".to_string(), Some(later.span))),
        Statement::Throw(t) => {
            compile_expression(&t.argument, ctx)?;
            ctx.blocks[ctx.current_block].terminator = HirTerminator::Throw { span: t.span };
            return Ok(true);
        }
        Statement::Try(t) => {
            let has_catch = t.catch_body.is_some();
            let has_finally = t.finally_body.is_some();
            if !has_catch && !has_finally {
                return Err(LowerError::Unsupported(
                    "try must have catch or finally".to_string(),
                    Some(t.span),
                ));
            }
            let prev_block = ctx.current_block;
            let after_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock {
                id: after_id,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });
            let try_entry_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock {
                id: try_entry_id,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });
            ctx.blocks[prev_block].terminator = HirTerminator::Jump {
                target: try_entry_id,
            };

            let exception_slot = ctx.next_slot;
            ctx.next_slot += 1;

            let exits = if has_catch && has_finally {
                let catch_body = t.catch_body.as_ref().expect("catch body");
                let finally_body = t.finally_body.as_ref().expect("finally body");

                // Each handler block is created after the code it guards, so a
                // region covers exactly its guarded blocks in code order.
                ctx.finally_frames.push(FinallyFrame { depth: ctx.construct_exits.len(), exits: Vec::new(), continue_target: None, return_slot: None });
                ctx.current_block = try_entry_id as usize;
                let try_exits = compile_statement(&t.body, ctx)?;
                let try_end_block = ctx.current_block;

                let catch_id = ctx.blocks.len() as HirBlockId;
                ctx.blocks.push(HirBlock {
                    id: catch_id,
                    ops: Vec::new(),
                    terminator: HirTerminator::Jump { target: 0 },
                });
                ctx.exception_regions.push(ExceptionRegion {
                    try_entry_block: try_entry_id,
                    handler_block: catch_id,
                    catch_slot: exception_slot,
                    is_finally: false,
                });

                ctx.current_block = catch_id as usize;
                let catch_exits = compile_catch_body(catch_body, t.catch_param.as_deref(), exception_slot, ctx)?;
                let frame = ctx.finally_frames.pop().expect("the try's finally frame");
                let catch_end_block = ctx.current_block;

                let (normal_entry, exception_entry, pending) = finally_entries(ctx, t.span);
                let finally_id = ctx.blocks.len() as HirBlockId;
                ctx.blocks.push(HirBlock {
                    id: finally_id,
                    ops: Vec::new(),
                    terminator: HirTerminator::Jump { target: 0 },
                });
                point_entries_at(ctx, normal_entry, exception_entry, finally_id);
                ctx.exception_regions.push(ExceptionRegion {
                    try_entry_block: catch_id,
                    handler_block: exception_entry,
                    catch_slot: exception_slot,
                    is_finally: true,
                });

                // Normal ends of the try and the catch run the finally block.
                if !try_exits {
                    ctx.blocks[try_end_block].terminator = HirTerminator::Jump { target: normal_entry };
                }
                if !catch_exits {
                    ctx.blocks[catch_end_block].terminator = HirTerminator::Jump { target: normal_entry };
                }

                ctx.current_block = finally_id as usize;
                let finally_exits = compile_finally_body(finally_body, ctx)?;
                let finally_end = ctx.current_block;
                let next = dispatch_finally_exits(ctx, frame, normal_entry, after_id, t.span);
                ctx.current_block = finally_end;
                if !finally_exits {
                    let rethrow = finally_rethrow_block(ctx, exception_slot, t.span);
                    ctx.blocks[ctx.current_block].terminator = HirTerminator::Branch {
                        cond: pending,
                        then_block: rethrow,
                        else_block: next,
                    };
                }

                // Code after the statement runs unless finally always
                // leaves, or both the try and the catch do.
                finally_exits || (try_exits && catch_exits)
            } else if has_catch {
                let catch_body = t.catch_body.as_ref().expect("catch body");
                ctx.current_block = try_entry_id as usize;
                let try_exits = compile_statement(&t.body, ctx)?;
                let try_end_block = ctx.current_block;

                let catch_id = ctx.blocks.len() as HirBlockId;
                ctx.blocks.push(HirBlock {
                    id: catch_id,
                    ops: Vec::new(),
                    terminator: HirTerminator::Jump { target: 0 },
                });
                ctx.exception_regions.push(ExceptionRegion {
                    try_entry_block: try_entry_id,
                    handler_block: catch_id,
                    catch_slot: exception_slot,
                    is_finally: false,
                });

                if !try_exits {
                    ctx.blocks[try_end_block].terminator = HirTerminator::Jump { target: after_id };
                }

                ctx.current_block = catch_id as usize;
                let catch_exits = compile_catch_body(catch_body, t.catch_param.as_deref(), exception_slot, ctx)?;
                if !catch_exits {
                    ctx.blocks[ctx.current_block].terminator =
                        HirTerminator::Jump { target: after_id };
                } else {
                    ctx.blocks[ctx.current_block].terminator = terminator_for_exit(ctx);
                }

                try_exits && catch_exits
            } else {
                let finally_body = t.finally_body.as_ref().expect("finally body");
                // The body is lowered before its finally block exists, so the
                // region covers exactly the body's blocks in code order.
                ctx.finally_frames.push(FinallyFrame { depth: ctx.construct_exits.len(), exits: Vec::new(), continue_target: None, return_slot: None });
                ctx.current_block = try_entry_id as usize;
                let try_exits = compile_statement(&t.body, ctx)?;
                let try_end_block = ctx.current_block;
                let frame = ctx.finally_frames.pop().expect("the try's finally frame");

                let (normal_entry, exception_entry, pending) = finally_entries(ctx, t.span);
                let finally_id = ctx.blocks.len() as HirBlockId;
                ctx.blocks.push(HirBlock {
                    id: finally_id,
                    ops: Vec::new(),
                    terminator: HirTerminator::Jump { target: 0 },
                });
                point_entries_at(ctx, normal_entry, exception_entry, finally_id);
                ctx.exception_regions.push(ExceptionRegion {
                    try_entry_block: try_entry_id,
                    handler_block: exception_entry,
                    catch_slot: exception_slot,
                    is_finally: true,
                });

                if !try_exits {
                    // Normal completion runs the finally block too.
                    ctx.blocks[try_end_block].terminator = HirTerminator::Jump { target: normal_entry };
                }

                ctx.current_block = finally_id as usize;
                let finally_exits = compile_finally_body(finally_body, ctx)?;
                let finally_end = ctx.current_block;
                let next = dispatch_finally_exits(ctx, frame, normal_entry, after_id, t.span);
                ctx.current_block = finally_end;
                if !finally_exits {
                    let rethrow = finally_rethrow_block(ctx, exception_slot, t.span);
                    ctx.blocks[ctx.current_block].terminator = HirTerminator::Branch {
                        cond: pending,
                        then_block: rethrow,
                        else_block: next,
                    };
                }

                try_exits || finally_exits
            };

            ctx.current_block = after_id as usize;
            return Ok(exits);
        }
        Statement::Expression(e) => {
            compile_expression(&e.expression, ctx)?;
            let finish = match ctx.completion {
                Some(id) if e.id.0 & (1 << 31) == 0 => HirOp::StoreLocal { id, span: e.span },
                _ => HirOp::Pop { span: e.span },
            };
            op(ctx, finish);
            return Ok(false);
        }
        Statement::Empty(_) => return Ok(false),
        Statement::If(i) => {
            let cond_slot = ctx.next_slot;
            ctx.next_slot += 1;
            compile_expression(&i.condition, ctx)?;
            ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                id: cond_slot,
                span: i.span,
            });

            let then_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock {
                id: then_id,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });
            let else_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock {
                id: else_id,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });
            let merge_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock {
                id: merge_id,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });

            ctx.blocks[ctx.current_block].terminator = HirTerminator::Branch {
                cond: cond_slot,
                then_block: then_id,
                else_block: else_id,
            };

            ctx.current_block = then_id as usize;
            let wrapped_then = wrap_annex_b_function_clause(&i.then_branch, ctx.strict);
            let then_statement = wrapped_then.as_ref().unwrap_or(i.then_branch.as_ref());
            let then_returns = compile_statement(then_statement, ctx)?;
            ctx.blocks[ctx.current_block].terminator = if then_returns {
                terminator_for_exit(ctx)
            } else {
                HirTerminator::Jump { target: merge_id }
            };

            ctx.current_block = else_id as usize;
            let else_returns = if let Some(ref else_b) = i.else_branch {
                let wrapped_else = wrap_annex_b_function_clause(else_b, ctx.strict);
                let else_statement = wrapped_else.as_ref().unwrap_or(else_b);
                compile_statement(else_statement, ctx)?
            } else {
                false
            };
            ctx.blocks[ctx.current_block].terminator = if else_returns {
                terminator_for_exit(ctx)
            } else {
                HirTerminator::Jump { target: merge_id }
            };

            ctx.current_block = merge_id as usize;
        }
        Statement::With(w) => {
            compile_expression(&w.object, ctx)?;
            op(
                ctx,
                HirOp::CallBuiltin {
                    builtin: b("Object", "requireObjectCoercible"),
                    argc: 1,
                    span: w.span,
                },
            );
            op(ctx, HirOp::CallBuiltin { builtin: b("Object", "toObject"), argc: 1, span: w.span });
            let with_slot = alloc_slot(ctx);
            op(
                ctx,
                HirOp::StoreLocal {
                    id: with_slot,
                    span: w.span,
                },
            );
            let is_env = matches!(w.object.as_ref(), Expression::Identifier(id) if id.name == EVAL_ENV_NAME);
            let with_binding_name = format!("{}{}", if is_env { EVAL_ENV_PREFIX } else { "__liora_with_scope_slot_" }, NEXT_SCOPED_NAME.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
            ctx.locals.insert(with_binding_name.clone(), with_slot);
            ctx.with_object_slots.push(with_slot);
            ctx.with_binding_names.push(with_binding_name);
            let body_exits = compile_statement(&w.body, ctx)?;
            let _ = ctx.with_object_slots.pop();
            let _ = ctx.with_binding_names.pop();
            return Ok(body_exits);
        }
        Statement::While(w) => {
            let cond_slot = ctx.next_slot;
            ctx.next_slot += 1;
            let patch_start = ctx.blocks.len();

            let loop_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock {
                id: loop_id,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });
            let body_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock {
                id: body_id,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });

            ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump { target: loop_id };

            ctx.current_block = loop_id as usize;
            compile_expression(&w.condition, ctx)?;
            ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                id: cond_slot,
                span: w.span,
            });
            // `a && b` ends the condition in a later block than it began.
            let condition_end = ctx.current_block;

            let while_exit_placeholder: HirBlockId = u32::MAX - 0x4000_0001 - ctx.blocks.len() as u32 * 4;
            loop_stack_push(ctx, loop_id, while_exit_placeholder);
            let loop_label = ctx.current_loop_label.take();
            if let Some(label) = loop_label.as_ref() {
                ctx.label_map
                    .insert(label.clone(), (loop_id, while_exit_placeholder));
            }
            ctx.current_block = body_id as usize;
            let body_exits = compile_statement(&w.body, ctx)?;
            loop_stack_pop(ctx);
            if !body_exits {
                ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump { target: loop_id };
            } else {
                ctx.blocks[ctx.current_block].terminator = terminator_for_exit(ctx);
            }

            ctx.blocks.push(HirBlock {
                id: ctx.blocks.len() as HirBlockId,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });
            let exit_id = ctx.blocks.len() as HirBlockId - 1;
            for block in ctx.blocks.iter_mut().skip(patch_start) {
                match &mut block.terminator {
                    HirTerminator::Jump { target } => {
                        if *target == while_exit_placeholder {
                            *target = exit_id;
                        }
                    }
                    HirTerminator::Branch { else_block, .. } => {
                        if *else_block == while_exit_placeholder {
                            *else_block = exit_id;
                        }
                    }
                    _ => {}
                }
            }
            if let Some(label) = loop_label
                && let Some((_, exit)) = ctx.label_map.get_mut(&label)
                && *exit == while_exit_placeholder
            {
                *exit = exit_id;
            }
            ctx.blocks[condition_end].terminator = HirTerminator::Branch {
                cond: cond_slot,
                then_block: body_id,
                else_block: exit_id,
            };

            ctx.current_block = exit_id as usize;
        }
        Statement::DoWhile(d) => {
            let cond_slot = ctx.next_slot;
            ctx.next_slot += 1;
            let patch_start = ctx.blocks.len();

            let body_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock {
                id: body_id,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });
            let cond_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock {
                id: cond_id,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });

            ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump { target: body_id };

            let dowhile_exit_placeholder: HirBlockId = u32::MAX - 0x4000_0003 - ctx.blocks.len() as u32 * 4;
            loop_stack_push(ctx, cond_id, dowhile_exit_placeholder);
            let loop_label = ctx.current_loop_label.take();
            if let Some(label) = loop_label.as_ref() {
                ctx.label_map
                    .insert(label.clone(), (cond_id, dowhile_exit_placeholder));
            }
            ctx.current_block = body_id as usize;
            let body_exits = compile_statement(&d.body, ctx)?;
            loop_stack_pop(ctx);
            if !body_exits {
                ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump { target: cond_id };
            } else {
                ctx.blocks[ctx.current_block].terminator = terminator_for_exit(ctx);
            }

            ctx.current_block = cond_id as usize;
            compile_expression(&d.condition, ctx)?;
            ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                id: cond_slot,
                span: d.span,
            });
            let condition_end = ctx.current_block;

            ctx.blocks.push(HirBlock {
                id: ctx.blocks.len() as HirBlockId,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });
            let exit_id = ctx.blocks.len() as HirBlockId - 1;
            for block in ctx.blocks.iter_mut().skip(patch_start) {
                match &mut block.terminator {
                    HirTerminator::Jump { target } => {
                        if *target == dowhile_exit_placeholder {
                            *target = exit_id;
                        }
                    }
                    HirTerminator::Branch { else_block, .. } => {
                        if *else_block == dowhile_exit_placeholder {
                            *else_block = exit_id;
                        }
                    }
                    _ => {}
                }
            }
            if let Some(label) = loop_label
                && let Some((_, exit)) = ctx.label_map.get_mut(&label)
                && *exit == dowhile_exit_placeholder
            {
                *exit = exit_id;
            }
            ctx.blocks[condition_end].terminator = HirTerminator::Branch {
                cond: cond_slot,
                then_block: body_id,
                else_block: exit_id,
            };

            ctx.current_block = exit_id as usize;
        }
        Statement::VarDecl(d) => {
            for decl in &d.declarations {
                compile_declarator(decl, ctx)?;
            }
            return Ok(false);
        }
        Statement::LetDecl(d) => {
            for decl in &d.declarations {
                compile_declarator(decl, ctx)?;
            }
            return Ok(false);
        }
        Statement::ConstDecl(d) => {
            for decl in &d.declarations {
                compile_declarator(decl, ctx)?;
            }
            return Ok(false);
        }
        Statement::FunctionDecl(_) => return Ok(false),
        Statement::ClassDecl(c) => {
            let ce = ClassExprData {
                id: c.id,
                span: c.span,
                name: Some(c.name.clone()),
                inferred_name: false,
                superclass: c.superclass.clone(),
                body: c.body.clone(),
            };
            compile_class_expr(&ce, ctx)?;
            // Stack: [..., ctor_fn]

            // Store locally for use within this scope.
            let slot = ctx.locals.slot_or_next(&c.name, &mut ctx.next_slot);
            op(ctx, HirOp::Dup { span: c.span });
            op(
                ctx,
                HirOp::StoreLocal {
                    id: slot,
                    span: c.span,
                },
            );
            note_initialized(&c.name, ctx);

            // A top-level class is also published to globalThis so other scripts
            // can reach it by name. A class inside a function stays local to it.
            if ctx.publishes_classes {
                // SetProp needs [value, obj] with obj (globalThis) on top.
                op(
                    ctx,
                    HirOp::LoadConst {
                        value: HirConst::Global("globalThis".to_string()),
                        span: c.span,
                    },
                );
                op(
                    ctx,
                    HirOp::SetProp {
                        key: c.name.clone(),
                        span: c.span,
                    },
                );
                op(ctx, HirOp::Pop { span: c.span });
            } else {
                op(ctx, HirOp::Pop { span: c.span });
            }
            return Ok(false);
        }
        Statement::For(f) => {
            let iteration_bindings = ctx.iteration_bindings.take().unwrap_or_default();
            ctx.head_names.clear();
            let cond_slot = ctx.next_slot;
            ctx.next_slot += 1;
            let patch_start = ctx.blocks.len();

            if let Some(ref init) = f.init {
                let completion = ctx.completion.take();
                let compiled = compile_statement(init, ctx);
                ctx.completion = completion;
                compiled?;
            }
            // Each iteration has its own copy of the head's `let` bindings.
            renew_bindings(&iteration_bindings, f.span, ctx);

            let loop_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock {
                id: loop_id,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });
            let body_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock {
                id: body_id,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });

            let update_placeholder: HirBlockId = u32::MAX - (ctx.blocks.len() as u32 * 2);
            let exit_placeholder: HirBlockId = update_placeholder - 1;

            ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump { target: loop_id };

            ctx.current_block = loop_id as usize;
            if let Some(ref cond) = f.condition {
                compile_expression(cond, ctx)?;
            } else {
                ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
                    value: HirConst::Int(1),
                    span: f.span,
                });
            }
            ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                id: cond_slot,
                span: f.span,
            });
            ctx.blocks[ctx.current_block].terminator = HirTerminator::Branch {
                cond: cond_slot,
                then_block: body_id,
                else_block: exit_placeholder,
            };

            loop_stack_push(ctx, update_placeholder, exit_placeholder);
            let loop_label = ctx.current_loop_label.take();
            if let Some(label) = loop_label.as_ref() {
                ctx.label_map.insert(
                    label.clone(),
                    (update_placeholder, exit_placeholder),
                );
            }
            ctx.current_block = body_id as usize;
            let body_exits = compile_statement(&f.body, ctx)?;
            loop_stack_pop(ctx);
            if !body_exits {
                ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump {
                    target: update_placeholder,
                };
            } else {
                ctx.blocks[ctx.current_block].terminator = terminator_for_exit(ctx);
            }

            ctx.blocks.push(HirBlock {
                id: ctx.blocks.len() as HirBlockId,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });
            let update_id = ctx.blocks.len() as HirBlockId - 1;
            ctx.current_block = update_id as usize;
            renew_bindings(&iteration_bindings, f.span, ctx);
            if let Some(ref upd) = f.update {
                compile_expression(upd, ctx)?;
                ctx.blocks[ctx.current_block]
                    .ops
                    .push(HirOp::Pop { span: f.span });
            }
            ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump { target: loop_id };

            ctx.blocks.push(HirBlock {
                id: ctx.blocks.len() as HirBlockId,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });
            let exit_id = ctx.blocks.len() as HirBlockId - 1;

            for block in ctx.blocks.iter_mut().skip(patch_start) {
                match &mut block.terminator {
                    HirTerminator::Jump { target } => {
                        if *target == update_placeholder {
                            *target = update_id;
                        } else if *target == exit_placeholder {
                            *target = exit_id;
                        }
                    }
                    HirTerminator::Branch { else_block, .. } => {
                        if *else_block == exit_placeholder {
                            *else_block = exit_id;
                        }
                    }
                    _ => {}
                }
            }

            if let Some(label) = loop_label
                && let Some((cont, exit)) = ctx.label_map.get_mut(&label)
            {
                if *cont == update_placeholder {
                    *cont = update_id;
                }
                if *exit == exit_placeholder {
                    *exit = exit_id;
                }
            }
            ctx.current_block = exit_id as usize;
        }
        Statement::ForIn(f) => {
            let iteration_bindings = ctx.iteration_bindings.take().unwrap_or_default();
            let right_slot = ctx.next_slot;
            ctx.next_slot += 1;
            let keys_slot = ctx.next_slot;
            ctx.next_slot += 1;
            let index_slot = ctx.next_slot;
            ctx.next_slot += 1;
            let iter_value_slot = ctx.next_slot;
            ctx.next_slot += 1;

            compile_expression(&f.right, ctx)?;
            for name in std::mem::take(&mut ctx.head_names) {
                note_initialized(&name, ctx);
            }
            ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                id: right_slot,
                span: f.span,
            });
            ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
                id: right_slot,
                span: f.span,
            });
            ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                builtin: b("Object", "forInKeys"),
                argc: 1,
                span: f.span,
            });
            ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                id: keys_slot,
                span: f.span,
            });
            ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
                value: HirConst::Int(0),
                span: f.span,
            });
            ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                id: index_slot,
                span: f.span,
            });

            let loop_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock {
                id: loop_id,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });
            let body_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock {
                id: body_id,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });
            let exit_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock {
                id: exit_id,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });
            // `continue` must advance the key index, so it targets this block.
            let next_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock {
                id: next_id,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });

            ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump { target: loop_id };

            let cond_slot = ctx.next_slot;
            ctx.next_slot += 1;
            ctx.current_block = loop_id as usize;
            ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
                id: index_slot,
                span: f.span,
            });
            ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
                id: keys_slot,
                span: f.span,
            });
            ctx.blocks[ctx.current_block].ops.push(HirOp::GetProp {
                key: "length".to_string(),
                span: f.span,
            });
            ctx.blocks[ctx.current_block]
                .ops
                .push(HirOp::Lt { span: f.span });
            ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                id: cond_slot,
                span: f.span,
            });
            ctx.blocks[ctx.current_block].terminator = HirTerminator::Branch {
                cond: cond_slot,
                then_block: body_id,
                else_block: exit_id,
            };

            loop_stack_push(ctx, next_id, exit_id);
            if let Some(label) = ctx.current_loop_label.take() {
                ctx.label_map.insert(label, (next_id, exit_id));
            }
            ctx.current_block = body_id as usize;
            ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
                id: keys_slot,
                span: f.span,
            });
            ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
                id: index_slot,
                span: f.span,
            });
            ctx.blocks[ctx.current_block]
                .ops
                .push(HirOp::GetPropDyn { span: f.span });
            ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                id: iter_value_slot,
                span: f.span,
            });
            // A key deleted since the loop began is skipped.
            op(ctx, HirOp::LoadLocal { id: right_slot, span: f.span });
            op(ctx, HirOp::LoadLocal { id: iter_value_slot, span: f.span });
            op(ctx, HirOp::CallBuiltin { builtin: b("Object", "forInLive"), argc: 2, span: f.span });
            op(ctx, HirOp::StoreLocal { id: cond_slot, span: f.span });
            let live_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock { id: live_id, ops: Vec::new(), terminator: HirTerminator::Jump { target: 0 } });
            ctx.blocks[ctx.current_block].terminator = HirTerminator::Branch { cond: cond_slot, then_block: live_id, else_block: next_id };
            ctx.current_block = live_id as usize;
            renew_bindings(&iteration_bindings, f.span, ctx);
            compile_for_in_of_left_from_slot(&f.left, iter_value_slot, "for-in", f.span, ctx)?;
            let body_exits = compile_statement(&f.body, ctx)?;
            loop_stack_pop(ctx);
            // Falling through the body reaches the increment; a body that
            // always exits (a return, throw, or jump) leaves its own jump in
            // place. The increment block is still filled: `continue` lands there.
            if !body_exits {
                ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump { target: next_id };
            }
            {
                ctx.current_block = next_id as usize;
                ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
                    id: index_slot,
                    span: f.span,
                });
                ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
                    value: HirConst::Int(1),
                    span: f.span,
                });
                ctx.blocks[ctx.current_block]
                    .ops
                    .push(HirOp::Add { span: f.span });
                ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                    id: index_slot,
                    span: f.span,
                });
                ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump { target: loop_id };
            }

            if let Some(label) = ctx.current_loop_label.take() {
                ctx.label_map.insert(label, (loop_id, exit_id));
            }
            ctx.current_block = exit_id as usize;
        }
        Statement::ForOf(f) => {
            let iteration_bindings = ctx.iteration_bindings.take().unwrap_or_default();
            // Use iterator protocol: call getIterator(iterable), then loop calling .next()
            let iter_slot = ctx.next_slot;
            ctx.next_slot += 1;
            let result_slot = ctx.next_slot;
            ctx.next_slot += 1;
            let done_slot = ctx.next_slot;
            ctx.next_slot += 1;
            let iter_value_slot = ctx.next_slot;
            ctx.next_slot += 1;
            let next_slot = alloc_slot(ctx);

            // Get iterator from iterable, naming the expression for a TypeError
            compile_expression(&f.right, ctx)?;
            for name in std::mem::take(&mut ctx.head_names) {
                note_initialized(&name, ctx);
            }
            push_source_text(&f.right, ctx, f.span);
            ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                builtin: b("Iterator", if f.is_await { "getAsyncIterator" } else { "getLoopIterator" }),
                argc: 2,
                span: f.span,
            });
            ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                id: iter_slot,
                span: f.span,
            });
            op(ctx, HirOp::LoadConst { value: HirConst::Undefined, span: f.span });
            op(ctx, HirOp::StoreLocal { id: next_slot, span: f.span });

            let loop_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock {
                id: loop_id,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });
            let body_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock {
                id: body_id,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });
            let exit_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock {
                id: exit_id,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });

            ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump { target: loop_id };

            // Guarded blocks are the ones made from here on: these must not be.
            let call_next = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock { id: call_next, ops: Vec::new(), terminator: HirTerminator::Jump { target: 0 } });
            let (spent, slow_next) = if f.is_await { (call_next, call_next) } else { (new_block(ctx, f.span), new_block(ctx, f.span)) };
            let (fetch_next, have_next) = (new_block(ctx, f.span), new_block(ctx, f.span));
            // Where the value is in its slot: the binding and the body.
            let guarded_start = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock { id: guarded_start, ops: Vec::new(), terminator: HirTerminator::Jump { target: 0 } });

            // Loop head: a built-in iterator steps by itself, for others call iter.next() and check done
            ctx.current_block = loop_id as usize;
            if !f.is_await {
                op(ctx, HirOp::LoadLocal { id: iter_slot, span: f.span });
                op(ctx, HirOp::StepIterator { span: f.span });
                op(ctx, HirOp::StoreLocal { id: done_slot, span: f.span });
                op(ctx, HirOp::StoreLocal { id: iter_value_slot, span: f.span });
                ctx.blocks[ctx.current_block].terminator =
                    HirTerminator::Branch { cond: done_slot, then_block: guarded_start, else_block: call_next };
            } else {
                ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump { target: call_next };
            }
            if !f.is_await {
                // A built-in iterator that has nothing left says so in the value slot.
                ctx.blocks[call_next as usize].terminator = HirTerminator::Branch { cond: iter_value_slot, then_block: spent, else_block: slow_next };
                ctx.current_block = spent as usize;
                op(ctx, HirOp::LoadConst { value: HirConst::Undefined, span: f.span });
                op(ctx, HirOp::StoreLocal { id: iter_slot, span: f.span });
                ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump { target: exit_id };
            }
            // `next` is read once, when the first step needs it.
            ctx.blocks[slow_next as usize].terminator = HirTerminator::Branch { cond: next_slot, then_block: have_next, else_block: fetch_next };
            ctx.current_block = fetch_next as usize;
            op(ctx, HirOp::LoadLocal { id: iter_slot, span: f.span });
            op(ctx, HirOp::GetProp { key: "next".to_string(), span: f.span });
            op(ctx, HirOp::StoreLocal { id: next_slot, span: f.span });
            ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump { target: have_next };
            ctx.current_block = have_next as usize;
            // Stack: [iter(receiver), "next"-method] → CallMethod(0) → result
            op(ctx, HirOp::LoadLocal { id: iter_slot, span: f.span });
            op(ctx, HirOp::LoadLocal { id: next_slot, span: f.span });
            ctx.blocks[ctx.current_block].ops.push(HirOp::CallMethod {
                argc: 0,
                span: f.span,
            });
            if f.is_await {
                ctx.blocks[ctx.current_block]
                    .ops
                    .push(HirOp::Await { span: f.span });
            }
            op(ctx, HirOp::CallBuiltin { builtin: b("Iterator", "requireResult"), argc: 1, span: f.span });
            ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                id: result_slot,
                span: f.span,
            });
            ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
                id: result_slot,
                span: f.span,
            });
            ctx.blocks[ctx.current_block].ops.push(HirOp::GetProp {
                key: "done".to_string(),
                span: f.span,
            });
            ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                id: done_slot,
                span: f.span,
            });
            ctx.blocks[ctx.current_block].terminator = HirTerminator::Branch {
                cond: done_slot,
                then_block: exit_id,
                else_block: body_id,
            };

            loop_stack_push(ctx, loop_id, exit_id);
            if let Some(label) = ctx.current_loop_label.take() {
                ctx.label_map.insert(label, (loop_id, exit_id));
            }

            // Body: extract value from result, bind to loop variable, run body
            ctx.current_block = body_id as usize;
            ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
                id: result_slot,
                span: f.span,
            });
            ctx.blocks[ctx.current_block].ops.push(HirOp::GetProp {
                key: "value".to_string(),
                span: f.span,
            });
            if f.is_await {
                ctx.blocks[ctx.current_block]
                    .ops
                    .push(HirOp::Await { span: f.span });
            }
            ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                id: iter_value_slot,
                span: f.span,
            });
            // Reading the value is outside the guarded part: its errors do not
            // close the iterator. The binding and the body are inside it.
            ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump { target: guarded_start };
            ctx.current_block = guarded_start as usize;
            renew_bindings(&iteration_bindings, f.span, ctx);
            // Leaving the binding or the body other than by finishing an
            // iteration closes the iterator.
            ctx.finally_frames.push(FinallyFrame {
                depth: ctx.construct_exits.len(),
                exits: Vec::new(),
                continue_target: Some(loop_id),
                return_slot: None,
            });
            compile_for_in_of_left_from_slot(&f.left, iter_value_slot, "for-of", f.span, ctx)?;
            let body_exits = compile_statement(&f.body, ctx)?;
            loop_stack_pop(ctx);
            if !body_exits {
                ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump { target: loop_id };
            } else {
                ctx.blocks[ctx.current_block].terminator = terminator_for_exit(ctx);
            }
            let close_frame = ctx.finally_frames.pop().expect("the loop's close frame");
            compile_for_of_close(ctx, close_frame, guarded_start, iter_slot, f.is_await, exit_id, f.span);

            if let Some(label) = ctx.current_loop_label.take() {
                ctx.label_map.insert(label, (loop_id, exit_id));
            }
            ctx.current_block = exit_id as usize;
        }
        Statement::Switch(s) => {
            let disc_slot = ctx.next_slot;
            ctx.next_slot += 1;
            compile_expression(&s.discriminant, ctx)?;
            ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                id: disc_slot,
                span: s.span,
            });

            let dispatch_block = ctx.current_block;
            let exit_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock {
                id: exit_id,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });

            let mut body_block_ids: Vec<HirBlockId> = Vec::new();
            for _case in &s.cases {
                let body_id = ctx.blocks.len() as HirBlockId;
                ctx.blocks.push(HirBlock {
                    id: body_id,
                    ops: Vec::new(),
                    terminator: HirTerminator::Jump { target: 0 },
                });
                body_block_ids.push(body_id);
            }

            let default_block_id = s
                .cases
                .iter()
                .enumerate()
                .find(|(_, c)| c.test.is_none())
                .map(|(i, _)| body_block_ids[i]);
            let no_match_target = default_block_id.unwrap_or(exit_id);

            let cases_with_test: Vec<(usize, &SwitchCase)> = s
                .cases
                .iter()
                .enumerate()
                .filter(|(_, c)| c.test.is_some())
                .collect();

            let mut entry_block = no_match_target;
            let mut next_else = no_match_target;
            for (idx, (i, case)) in cases_with_test.iter().enumerate().rev() {
                let check_id = ctx.blocks.len() as HirBlockId;
                ctx.blocks.push(HirBlock {
                    id: check_id,
                    ops: Vec::new(),
                    terminator: HirTerminator::Jump { target: 0 },
                });

                let cond_slot = ctx.next_slot;
                ctx.next_slot += 1;
                ctx.current_block = check_id as usize;
                let check_block_idx = ctx.current_block;
                ctx.blocks[check_block_idx].ops.push(HirOp::LoadLocal {
                    id: disc_slot,
                    span: case.span,
                });
                compile_expression(case.test.as_ref().unwrap(), ctx)?;
                ctx.blocks[ctx.current_block]
                    .ops
                    .push(HirOp::StrictEq { span: case.span });
                ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                    id: cond_slot,
                    span: case.span,
                });
                ctx.blocks[ctx.current_block].terminator = HirTerminator::Branch {
                    cond: cond_slot,
                    then_block: body_block_ids[*i],
                    else_block: next_else,
                };

                next_else = check_id;
                if idx == 0 {
                    entry_block = check_id;
                }
            }

            ctx.blocks[dispatch_block].terminator = HirTerminator::Jump {
                target: entry_block,
            };

            if let Some(label) = ctx.current_loop_label.take() {
                ctx.label_map.insert(label, (exit_id, exit_id));
            }
            ctx.switch_break_stack.push((exit_id, ctx.loop_stack.len()));
            ctx.construct_exits.push(exit_id);
            for (i, case) in s.cases.iter().enumerate() {
                let next_id = if i + 1 < s.cases.len() {
                    body_block_ids[i + 1]
                } else {
                    exit_id
                };
                ctx.current_block = body_block_ids[i] as usize;
                let mut hit_exit = false;
                for stmt in &case.body {
                    if let Some(declared) = block_function(stmt) {
                        copy_block_function(declared, ctx);
                        continue;
                    }
                    if compile_statement(stmt, ctx)? {
                        hit_exit = true;
                        break;
                    }
                }
                if !hit_exit {
                    ctx.blocks[ctx.current_block].terminator =
                        HirTerminator::Jump { target: next_id };
                }
            }
            ctx.switch_break_stack.pop();
            ctx.construct_exits.pop();

            ctx.current_block = exit_id as usize;
        }
        Statement::Break(b) => {
            let exit = if let Some(ref label) = b.label {
                let label = ctx.label_alias.get(label).unwrap_or(label);
                ctx.label_map.get(label).map(|(_, e)| *e).ok_or_else(|| {
                    LowerError::Unsupported(format!("unknown label '{}'", label), Some(b.span))
                })?
            } else if let Some(&(switch_exit, switch_loop_depth)) = ctx.switch_break_stack.last()
                && switch_loop_depth == ctx.loop_stack.len()
            {
                switch_exit
            } else if let Some((_, loop_exit)) = ctx.loop_stack.last() {
                *loop_exit
            } else {
                return Err(LowerError::Unsupported(
                    "break outside loop or switch".to_string(),
                    Some(b.span),
                ));
            };
            let depth = ctx.construct_exits.iter().rposition(|&e| e == exit).unwrap_or(0);
            if !route_through_finally(ctx, ExitKind::Break, exit, depth, b.span) {
                let break_block_id = ctx.blocks.len() as HirBlockId;
                ctx.blocks.push(HirBlock {
                    id: break_block_id,
                    ops: Vec::new(),
                    terminator: HirTerminator::Jump { target: exit },
                });
                ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump {
                    target: break_block_id,
                };
            }
            let unreachable_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock {
                id: unreachable_id,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: exit },
            });
            ctx.current_block = unreachable_id as usize;
        }
        Statement::Continue(c) => {
            let (cont, exit) = if let Some(ref label) = c.label {
                let label = ctx.label_alias.get(label).unwrap_or(label);
                ctx.label_map.get(label).copied().ok_or_else(|| {
                    LowerError::Unsupported(format!("unknown label '{}'", label), Some(c.span))
                })?
            } else {
                *ctx.loop_stack.last().ok_or_else(|| {
                    LowerError::Unsupported("continue outside loop".to_string(), Some(c.span))
                })?
            };
            let depth = ctx.construct_exits.iter().rposition(|&e| e == exit).unwrap_or(0);
            if !route_through_finally(ctx, ExitKind::Continue, cont, depth, c.span) {
                let cont_block_id = ctx.blocks.len() as HirBlockId;
                ctx.blocks.push(HirBlock {
                    id: cont_block_id,
                    ops: Vec::new(),
                    terminator: HirTerminator::Jump { target: cont },
                });
                ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump {
                    target: cont_block_id,
                };
            }
            let unreachable_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock {
                id: unreachable_id,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: exit },
            });
            ctx.current_block = unreachable_id as usize;
        }
        Statement::Block(_) | Statement::Labeled(_) | Statement::Return(_) => {
            unreachable!("compiled by compile_statement_in_scope")
        }
    }
    Ok(false)
}

fn load_super(ctx: &mut LowerCtx<'_>, span: Span) {
    let name = ctx.super_name.clone();
    load_binding(&name, ctx, span);
}

fn load_binding(name: &str, ctx: &mut LowerCtx<'_>, span: Span) {
    if let Some(&slot) = ctx.locals.get(name) {
        op(ctx, HirOp::LoadLocal { id: slot, span });
    } else if let Some(slot) = get_or_alloc_capture_slot(ctx, name) {
        op(ctx, HirOp::LoadLocal { id: slot, span });
    } else {
        op(
            ctx,
            HirOp::LoadConst {
                value: HirConst::Undefined,
                span,
            },
        );
    }
}

/// Prefix of the name that binds an object literal whose methods use `super`.
const HOME_OBJECT_PREFIX: &str = "__liora_home_";

/// Pushes the object `super.name` looks names up on: the parent's `prototype`, the parent itself
/// in a static member, or an object literal's prototype.
fn emit_super_base(ctx: &mut LowerCtx<'_>, span: Span) {
    let name = ctx.super_name.clone();
    if name.starts_with(HOME_OBJECT_PREFIX) {
        load_super(ctx, span);
        op(ctx, HirOp::CallBuiltin { builtin: b("Object", "getPrototypeOf"), argc: 1, span });
        return;
    }
    if let Some(home) = class_home_name(&name) {
        load_binding(&home, ctx, span);
        op(ctx, HirOp::SuperBase { is_static: ctx.static_home, span });
        return;
    }
    if !is_no_parent(&name) {
        load_super(ctx, span);
        if ctx.static_home {
            return;
        }
    } else {
        let parent = if ctx.static_home { "Function" } else { "Object" };
        op(ctx, HirOp::LoadConst { value: HirConst::Global(parent.to_string()), span });
    }
    op(ctx, HirOp::GetProp { key: "prototype".to_string(), span });
}

/// Pushes a member expression's key.
fn emit_member_key(property: &MemberProperty, ctx: &mut LowerCtx<'_>, span: Span) -> Result<(), LowerError> {
    match property {
        MemberProperty::Identifier(name) => op(ctx, HirOp::LoadConst { value: HirConst::String(name.clone()), span }),
        MemberProperty::Expression(key) => compile_expression(key, ctx)?,
    }
    Ok(())
}

/// Pushes the current `this`, an arrow's enclosing one included.
fn emit_this(ctx: &mut LowerCtx<'_>, span: Span) -> Result<(), LowerError> {
    compile_expression(&Expression::This(ThisExpr { id: NodeId(u32::MAX), span }), ctx)
}

/// `super.name = value`, the value in a local: a setter of the parent runs on `this`, otherwise
/// `this` gets the property. Leaves nothing on the stack.
fn emit_super_store(member: &MemberExpr, key_slot: Option<u32>, value_slot: u32, ctx: &mut LowerCtx<'_>, span: Span) -> Result<(), LowerError> {
    emit_super_base(ctx, span);
    match key_slot {
        Some(slot) => op(ctx, HirOp::LoadLocal { id: slot, span }),
        None => emit_member_key(&member.property, ctx, span)?,
    }
    op(ctx, HirOp::LoadLocal { id: value_slot, span });
    emit_this(ctx, span)?;
    op(ctx, HirOp::CallBuiltin { builtin: b("Reflect", "set"), argc: 4, span });
    if ctx.strict {
        op(ctx, HirOp::CallBuiltin { builtin: b("Class", "requireStore"), argc: 1, span });
    }
    op(ctx, HirOp::Pop { span });
    Ok(())
}

/// Reads `this` before a computed key of `super[key]` is evaluated.
fn guard_super_this(property: &MemberProperty, ctx: &mut LowerCtx<'_>, span: Span) -> Result<(), LowerError> {
    if matches!(property, MemberProperty::Expression(_)) && (ctx.derived_ctor || ctx.is_arrow || ctx.eval_wrapper) {
        emit_this(ctx, span)?;
        op(ctx, HirOp::Pop { span });
    }
    Ok(())
}

fn is_super_member(member: &MemberExpr) -> bool {
    matches!(member.object.as_ref(), Expression::Super(_))
}

/// Pushes `new.target` for `span`, as the expression `new.target` would.
fn emit_new_target(ctx: &mut LowerCtx<'_>, span: Span) {
    if (ctx.is_arrow || ctx.eval_wrapper) && (ctx.locals.contains_key(NEW_TARGET_NAME) || ctx.outer_binding_names.contains(NEW_TARGET_NAME)) {
        let name = IdentifierExpr { id: NodeId(u32::MAX), span, name: NEW_TARGET_NAME.to_string() };
        let _ = compile_identifier_default(&name, ctx);
    } else if ctx.is_arrow {
        op(ctx, HirOp::LoadConst { value: HirConst::Undefined, span });
    } else {
        op(ctx, HirOp::LoadNewTarget { span });
    }
}

/// Pushes what `super(...)` calls: the prototype of the running constructor.
fn emit_super_constructor(ctx: &mut LowerCtx<'_>, span: Span) {
    if ctx.derived_ctor && !ctx.is_arrow && !ctx.eval_wrapper {
        op(ctx, HirOp::LoadCallee { span });
        load_super(ctx, span);
        op(ctx, HirOp::CallBuiltin { builtin: b("Class", "superConstructor"), argc: 2, span });
    } else {
        load_super(ctx, span);
    }
}

fn compile_super_call(
    args: &[CallArg],
    span: Span,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    if args_has_spread(args) {
        let super_expr = Expression::Super(SuperExpr { id: NodeId(u32::MAX), span });
        let this_expr = made_this(span);
        compile_call_with_spread(&super_expr, Some(&this_expr), args, None, ctx, span)?;
        hand_over_new_target(ctx, span);
        return bind_super_result(ctx, span);
    }
    // super(...args) compiles to SuperClass.call(this, ...args)
    // CallMethod expects: [this_receiver, callee, arg1, ...] on stack
    // We need: super as receiver, super.call as callee, then this + user args
    let super_slot = alloc_slot(ctx);
    emit_super_constructor(ctx, span);
    op(
        ctx,
        HirOp::StoreLocal {
            id: super_slot,
            span,
        },
    );
    op(
        ctx,
        HirOp::LoadLocal {
            id: super_slot,
            span,
        },
    );
    op(
        ctx,
        HirOp::GetProp {
            key: "call".to_string(),
            span,
        },
    );
    let call_fn_slot = alloc_slot(ctx);
    op(
        ctx,
        HirOp::StoreLocal {
            id: call_fn_slot,
            span,
        },
    );
    // Stack for CallMethod: push receiver (super), then callee (super.call), then args
    op(
        ctx,
        HirOp::LoadLocal {
            id: super_slot,
            span,
        },
    );
    op(
        ctx,
        HirOp::LoadLocal {
            id: call_fn_slot,
            span,
        },
    );
    compile_expression(&made_this(span), ctx)?;
    for arg in args {
        compile_call_arg(arg, ctx, span)?;
    }
    op(ctx, HirOp::LoadLocal { id: super_slot, span });
    op(ctx, HirOp::CallBuiltin { builtin: b("Class", "requireConstructor"), argc: 1, span });
    op(ctx, HirOp::Pop { span });
    op(
        ctx,
        HirOp::CallMethod {
            argc: 1 + args.len() as u32,
            span,
        },
    );
    hand_over_new_target(ctx, span);
    bind_super_result(ctx, span)
}

/// Sets `new.target` for the call just emitted, after its arguments, which may call functions of their own.
fn hand_over_new_target(ctx: &mut LowerCtx<'_>, span: Span) {
    let Some(call) = ctx.blocks[ctx.current_block].ops.pop() else { return };
    emit_new_target(ctx, span);
    op(ctx, HirOp::SetPendingNewTarget { span });
    op(ctx, call);
}

/// `this` is what `super(...)` gave, and it gets the class's instance fields.
fn bind_super_result(ctx: &mut LowerCtx<'_>, span: Span) -> Result<(), LowerError> {
    if let Some(slot) = this_slot(ctx) {
        derived::once(slot, span, ctx);
    }
    if ctx.is_arrow {
        compile_expression(&made_this(span), ctx)?;
        op(ctx, HirOp::Swap { span });
        op(ctx, HirOp::CallBuiltin { builtin: b("Class", "bindSuper"), argc: 2, span });
    } else {
        op(ctx, HirOp::BindSuperThis { span });
    }
    refresh_arrow_this(ctx, span);
    if let Some(inits) = ctx.field_inits.clone() {
        for init in inits.iter() {
            compile_statement(init, ctx)?;
        }
    }
    Ok(())
}

/// Adds the private static methods and accessors of the class to its constructor.
fn install_static_private_methods(body: &ClassBody, ctor_slot: u32, span: Span, ctx: &mut LowerCtx<'_>) -> Result<(), LowerError> {
    for (key, parts) in class::method_names(body, true) {
        op(ctx, HirOp::LoadLocal { id: ctor_slot, span });
        class::push_key(&key, span, ctx)?;
        for part in &parts {
            if part.is_empty() {
                op(ctx, HirOp::LoadConst { value: HirConst::Undefined, span });
            } else {
                class::push_key(part, span, ctx)?;
            }
        }
        op(ctx, HirOp::CallBuiltin { builtin: b("Private", "addMethod"), argc: 5, span });
        op(ctx, HirOp::Pop { span });
    }
    Ok(())
}

fn compile_class_expr(ce: &ClassExprData, ctx: &mut LowerCtx<'_>) -> Result<(), LowerError> {
    let span = ce.span;
    let private_kinds = class::private_kinds(&ce.body);
    if !private_kinds.is_empty() {
        class::declare_names(&private_kinds, span, ctx);
    }

    // A class with a name binds it inside its own body, over any outer binding.
    let self_slot = ce.name.as_ref().filter(|_| !ce.inferred_name).map(|name| {
        ctx.locals.push_scope();
        let slot = alloc_slot(ctx);
        ctx.locals.bind_scoped(name, slot);
        note_lexical(name, true, ctx);
        op(ctx, HirOp::Declare { slot, start: Start::Uninitialized, span });
        slot
    });

    // The superclass gets its own scoped `__super__` binding, so the constructor
    // and methods of this class capture this class's parent, not a later class's.
    let has_super = ce.superclass.is_some();
    let outer_super_name = ctx.super_name.clone();
    let super_scope = if let Some(superclass_expr) = &ce.superclass {
        compile_expression(superclass_expr, ctx)?;
        op(ctx, HirOp::CallBuiltin { builtin: b("Object", "classHeritage"), argc: 1, span });
        let s = alloc_slot(ctx);
        ctx.locals.push_scope();
        let name = class_super_name(ce.id, true);
        ctx.super_name = name.clone();
        if ctx.allow_function_captures {
            ctx.locals.bind_scoped(&name, s);
        } else {
            // Top-level code: the class constructor is compiled separately and
            // captures its parent by this unique name.
            ctx.locals.bind_plain(&name, s);
        }
        renew_bindings(&[s], span, ctx);
        op(ctx, HirOp::StoreLocal { id: s, span });
        true
    } else {
        // `super.name` in it starts at `Object.prototype`, not at an enclosing class's parent.
        ctx.super_name = class_super_name(ce.id, false);
        false
    };
    let home_slot = class_home_name(&ctx.super_name).map(|name| {
        let slot = alloc_slot(ctx);
        ctx.locals.push_scope();
        if ctx.allow_function_captures {
            ctx.locals.bind_scoped(&name, slot);
        } else {
            ctx.locals.bind_plain(&name, slot);
        }
        renew_bindings(&[slot], span, ctx);
        slot
    });

    let has_keys = ce.body.members.iter().any(|member| matches!(member.key, ClassMemberKey::Computed(_)));
    if has_keys {
        ctx.locals.push_scope();
    }
    let keyed = evaluate_computed_keys(ce, ctx)?;
    let ce = &keyed;
    class::compile_private_methods(&ce.body, span, ctx)?;

    // Find the constructor method if present.
    let constructor_member = ce.body.members.iter().find(|m| {
        matches!(&m.key, ClassMemberKey::Ident(name) if name == "constructor") && !m.is_static
    });

    let ctor_fe = if let Some(member) = constructor_member {
        if let ClassMemberKind::Method(fe) = &member.kind {
            fe.clone()
        } else {
            make_default_ctor(ce, span)
        }
    } else {
        make_default_ctor(ce, span)
    };
    let mut ctor_fe = with_instance_fields(ctor_fe, ce, span);
    ctor_fe.name = ce.name.clone();
    ctor_fe.inferred_name = true;
    if let Some(name) = ce.name.as_ref().filter(|_| !ce.inferred_name) {
        note_initialized(name, ctx);
    }

    compile_function_expr(&ctor_fe, ctx)?;
    // Stack: [..., ctor_fn]
    if let Some(slot) = self_slot {
        op(ctx, HirOp::Dup { span });
        op(ctx, HirOp::StoreLocal { id: slot, span });
    }
    if let Some(slot) = home_slot {
        op(ctx, HirOp::Dup { span });
        op(ctx, HirOp::StoreLocal { id: slot, span });
    }

    // Stack: [..., ctor_fn]

    // Save ctor in a slot; original stays on stack as the final result of this expression.
    let ctor_slot = alloc_slot(ctx);
    op(ctx, HirOp::Dup { span });
    op(
        ctx,
        HirOp::StoreLocal {
            id: ctor_slot,
            span,
        },
    );
    // Stack: [..., ctor_fn]

    // Create an explicit prototype object for the constructor so that:
    //   - `new ClassName()` can inherit from it
    //   - methods can be stored on it
    let proto_slot = alloc_slot(ctx);
    op(ctx, HirOp::NewObject { span });
    op(ctx, HirOp::Dup { span });
    op(
        ctx,
        HirOp::StoreLocal {
            id: proto_slot,
            span,
        },
    );
    // Stack: [..., ctor_fn, proto_obj]

    // proto.constructor = ctor: SetProp needs [value, obj] with obj on top.
    op(
        ctx,
        HirOp::LoadLocal {
            id: ctor_slot,
            span,
        },
    ); // value
    op(ctx, HirOp::Swap { span }); // proto_obj (obj) goes back to top
    op(
        ctx,
        HirOp::SetProp {
            key: "constructor".to_string(),
            span,
        },
    );
    op(ctx, HirOp::Pop { span });
    // Stack: [..., ctor_fn]

    // ctor.prototype = proto: SetProp needs [value, obj] with obj on top.
    op(
        ctx,
        HirOp::LoadLocal {
            id: proto_slot,
            span,
        },
    ); // value
    op(
        ctx,
        HirOp::LoadLocal {
            id: ctor_slot,
            span,
        },
    ); // obj (ctor_fn) on top
    op(
        ctx,
        HirOp::SetProp {
            key: "prototype".to_string(),
            span,
        },
    );
    op(ctx, HirOp::Pop { span });
    // Stack: [..., ctor_fn]

    // Set up prototype chain if extends is present.
    // CallBuiltin(setPrototypeOf, 2) pops args: buf[1] = top (2nd arg), buf[0] = next (1st arg).
    if has_super {
        op(ctx, HirOp::LoadLocal { id: proto_slot, span });
        op(ctx, HirOp::LoadLocal { id: ctor_slot, span });
        load_super(ctx, span);
        load_super(ctx, span);
        op(ctx, HirOp::CallBuiltin { builtin: b("Class", "heritageSource"), argc: 1, span });
        op(ctx, HirOp::GetProp { key: "prototype".to_string(), span });
        op(ctx, HirOp::CallBuiltin { builtin: b("Class", "link"), argc: 4, span });
        op(ctx, HirOp::Pop { span });
    }
    // Stack: [..., ctor_fn]

    // Install prototype methods and static members. Every method exists before the first static
    // field's value runs.
    let is_field = |member: &&ClassMember| matches!(member.kind, ClassMemberKind::Field(_));
    let methods = ce.body.members.iter().filter(|member| !is_field(member));
    let mut fields_started = false;
    for member in methods.chain(ce.body.members.iter().filter(is_field)) {
        if !fields_started && is_field(&member) {
            fields_started = true;
            install_static_private_methods(&ce.body, ctor_slot, span, ctx)?;
        }
        if !member.is_static
            && let ClassMemberKey::Ident(name) = &member.key
            && name == "constructor"
        {
            continue;
        }
        let target = if member.is_static { ctor_slot } else { proto_slot };
        match &member.kind {
            ClassMemberKind::Method(_) | ClassMemberKind::Get(_) | ClassMemberKind::Set(_) if matches!(member.key, ClassMemberKey::PrivateIdent(_)) => {}
            ClassMemberKind::Method(fe) | ClassMemberKind::Get(fe) | ClassMemberKind::Set(fe) => {
                ctx.next_static_home = member.is_static;
                compile_function_expr(fe, ctx)?;
                let (prefix, is_getter) = match member.kind {
                    ClassMemberKind::Get(_) => ("get ", true),
                    ClassMemberKind::Set(_) => ("set ", false),
                    _ => ("", false),
                };
                if let ClassMemberKey::Computed(key) = &member.key {
                    names::name_by_key(key, prefix, span, ctx)?;
                }
                let function = alloc_slot(ctx);
                op(ctx, HirOp::StoreLocal { id: function, span });
                op(ctx, HirOp::LoadLocal { id: target, span });
                match &member.key {
                    ClassMemberKey::Ident(name) | ClassMemberKey::PrivateIdent(name) => op(ctx, HirOp::LoadConst { value: HirConst::String(name.clone()), span }),
                    ClassMemberKey::Computed(key) => compile_expression(key, ctx)?,
                }
                op(ctx, HirOp::LoadLocal { id: function, span });
                if matches!(member.kind, ClassMemberKind::Method(_)) {
                    op(ctx, HirOp::CallBuiltin { builtin: b("Class", "method"), argc: 3, span });
                } else {
                    op(ctx, HirOp::LoadConst { value: HirConst::Bool(is_getter), span });
                    op(ctx, HirOp::CallBuiltin { builtin: b("Class", "accessor"), argc: 4, span });
                }
                op(ctx, HirOp::Pop { span });
            }
            ClassMemberKind::Field(_) if !member.is_static => {}
            ClassMemberKind::Field(init) => {
                let private = matches!(member.key, ClassMemberKey::PrivateIdent(_));
                if private {
                    op(ctx, HirOp::LoadLocal { id: ctor_slot, span });
                    if let ClassMemberKey::PrivateIdent(name) = &member.key {
                        class::push_key(name, span, ctx)?;
                    }
                } else if matches!(member.key, ClassMemberKey::Computed(_)) {
                    op(ctx, HirOp::LoadLocal { id: ctor_slot, span });
                    if let ClassMemberKey::Computed(key) = &member.key {
                        compile_expression(key, ctx)?;
                    }
                }
                match init {
                    Some(init) => {
                        compile_static_initializer(init, ctor_slot, ctx)?;
                        if let (ClassMemberKey::Computed(key), true) = (&member.key, names::is_anonymous_function(init)) {
                            names::name_by_key(key, "", span, ctx)?;
                        }
                    }
                    None => op(ctx, HirOp::LoadConst { value: HirConst::Undefined, span }),
                }
                match &member.key {
                    ClassMemberKey::PrivateIdent(_) => op(ctx, HirOp::CallBuiltin { builtin: b("Private", "addField"), argc: 3, span }),
                    ClassMemberKey::Computed(_) => {
                        op(ctx, HirOp::DefineNext { span });
                        op(ctx, HirOp::SetPropDyn { span });
                    }
                    ClassMemberKey::Ident(name) => {
                        op(ctx, HirOp::LoadLocal { id: ctor_slot, span });
                        op(ctx, HirOp::DefineNext { span });
                        op(ctx, HirOp::SetProp { key: name.clone(), span });
                    }
                }
                op(ctx, HirOp::Pop { span });
            }
        }
    }
    if !fields_started {
        install_static_private_methods(&ce.body, ctor_slot, span, ctx)?;
    }

    // Class methods are not enumerable, and neither is `constructor`.
    op(ctx, HirOp::LoadLocal { id: proto_slot, span });
    op(ctx, HirOp::CallBuiltin { builtin: b("Object", "hideMethods"), argc: 1, span });
    op(ctx, HirOp::Pop { span });
    op(ctx, HirOp::LoadLocal { id: ctor_slot, span });
    op(ctx, HirOp::LoadConst { value: HirConst::String("prototype".to_string()), span });
    op(ctx, HirOp::CallBuiltin { builtin: b("Object", "hideMethods"), argc: 2, span });
    op(ctx, HirOp::Pop { span });

    if has_keys {
        ctx.locals.pop_scope();
    }
    if home_slot.is_some() {
        ctx.locals.pop_scope();
    }
    if super_scope {
        ctx.locals.pop_scope();
    }
    ctx.super_name = outer_super_name;
    if self_slot.is_some() {
        ctx.locals.pop_scope();
    }
    if !private_kinds.is_empty() {
        ctx.locals.pop_scope();
    }
    // The original ctor_fn is still on the stack as the class expression result.
    Ok(())
}


/// Evaluates each computed member key once, in order, and returns the class with those keys
/// replaced by reads of the results, which the constructor captures for its fields.
fn evaluate_computed_keys(ce: &ClassExprData, ctx: &mut LowerCtx<'_>) -> Result<ClassExprData, LowerError> {
    let mut keyed = ce.clone();
    keyed.body = keyed_body(ce.id, &ce.body);
    for (member, original) in keyed.body.members.iter().zip(&ce.body.members) {
        let (ClassMemberKey::Computed(key), ClassMemberKey::Computed(expression)) = (&member.key, &original.key) else { continue };
        let Expression::Identifier(read) = key.as_ref() else { continue };
        let span = member.span;
        // ToPropertyKey converts the key above a base object that it checks first.
        op(ctx, HirOp::LoadConst { value: HirConst::Bool(true), span });
        compile_expression(expression, ctx)?;
        op(ctx, HirOp::ToPropertyKey { span });
        op(ctx, HirOp::Swap { span });
        op(ctx, HirOp::Pop { span });
        if member.is_static {
            op(ctx, HirOp::CallBuiltin { builtin: b("Object", "staticMemberKey"), argc: 1, span });
        }
        let slot = alloc_slot(ctx);
        if ctx.allow_function_captures {
            ctx.locals.bind_scoped(&read.name, slot);
        } else {
            ctx.locals.bind_plain(&read.name, slot);
        }
        renew_bindings(&[slot], span, ctx);
        op(ctx, HirOp::StoreLocal { id: slot, span });
    }
    Ok(keyed)
}

/// The members with each computed key replaced by a read of a variable of this class.
fn keyed_body(class: NodeId, body: &ClassBody) -> ClassBody {
    let mut keyed = body.clone();
    for (index, member) in keyed.members.iter_mut().enumerate() {
        if matches!(member.key, ClassMemberKey::Computed(_)) {
            let name = format!("{COMPUTED_KEY_PREFIX}{}_{index}", class.0);
            member.key = ClassMemberKey::Computed(Box::new(Expression::Identifier(IdentifierExpr { id: NodeId(u32::MAX), span: member.span, name })));
        }
    }
    keyed
}

const COMPUTED_KEY_PREFIX: &str = "__liora_key_";

/// Marks the block that carries a constructor's instance fields to its `super(...)`.
const FIELD_INITS: NodeId = NodeId(u32::MAX - 1);

/// Marks the block of a base class constructor's fields, which run before its parameters are bound.
const BASE_FIELD_INITS: NodeId = NodeId(u32::MAX - 3);

/// Instance fields (`x = 1;`, `#y;`) become assignments to `this` at the
/// start of the constructor, or right after `super(...)` in a subclass.
fn with_instance_fields(mut ctor: FunctionExprData, ce: &ClassExprData, span: Span) -> FunctionExprData {
    // The constructor's source text is the whole class.
    ctor.span = span;
    let has_methods = !class::method_names(&ce.body, false).is_empty();
    if !has_methods && !ce.body.members.iter().any(|m| !m.is_static && matches!(m.kind, ClassMemberKind::Field(_))) {
        return ctor;
    }
    // Instance field initializers may hold arrows, which need this constructor's `this`.
    ctor.contains_arrow = true;
    ctor.has_eval |= ce.body.field_eval;
    let synthetic = NodeId(u32::MAX);
    let mut assignments: Vec<Statement> = class::method_names(&ce.body, false)
        .into_iter()
        .map(|(key, parts)| {
            let [method, getter, setter] = parts;
            class::marker("methods", vec![class::var(&key, span), class::var(&method, span), class::var(&getter, span), class::var(&setter, span)], span)
        })
        .collect();
    assignments.extend(ce.body.members.iter().filter(|m| !m.is_static).filter_map(|m| {
        let ClassMemberKind::Field(init) = &m.kind else { return None };
        let mut value = init.clone().unwrap_or_else(|| {
            Box::new(Expression::Identifier(IdentifierExpr { id: synthetic, span, name: "undefined".to_string() }))
        });
        Some(match &m.key {
            ClassMemberKey::Ident(name) => class::marker("field", vec![class::text(name, span), *value], span),
            ClassMemberKey::PrivateIdent(name) => class::marker("private", vec![class::var(name, span), *value], span),
            ClassMemberKey::Computed(key) => {
                if names::is_anonymous_function(&value) {
                    value = names::named_by_key(value, key, span);
                }
                class::marker("computed", vec![key.as_ref().clone(), *value], span)
            }
        })
    }));
    if let Statement::Block(block) = std::rc::Rc::make_mut(&mut ctor.body) {
        let own_statement = if ce.superclass.is_some() {
            block
                .body
                .iter()
                .position(|statement| {
                    matches!(statement, Statement::Expression(e)
                        if matches!(e.expression.as_ref(), Expression::Call(call) if matches!(call.callee.as_ref(), Expression::Super(_))))
                })
                .map(|i| i + 1)
        } else {
            Some(0)
        };
        match own_statement {
            Some(0) => block.body.insert(0, Statement::Block(BlockStmt { id: BASE_FIELD_INITS, span, body: assignments })),
            Some(at) => {
                block.body.splice(at..at, assignments);
            }
            // Lowering puts them where the call is.
            None => block.body.insert(0, Statement::Block(BlockStmt { id: FIELD_INITS, span, body: assignments })),
        }
    }
    ctor
}

/// Marks the rest array that a derived class's default constructor passes on: it is not iterated.
const DEFAULT_CONSTRUCTOR_ARGS: NodeId = NodeId(u32::MAX - 2);

fn make_default_ctor(ce: &ClassExprData, span: Span) -> FunctionExprData {
    use crate::frontend::ast::*;
    // Use a deterministic NodeId derived from the class's id so pre-scanning
    // and compilation produce matching IDs. Bit 30 is set to distinguish from
    // real AST NodeIds (real ones are assigned sequentially from 0).
    let synthetic_id = NodeId(ce.id.0 | 0x40000000);
    let inner_id = NodeId(u32::MAX);
    if ce.superclass.is_some() {
        // Default constructor with super: constructor(...args) { super(...args); }
        FunctionExprData {
            class_ctor: true,
            id: synthetic_id,
            source: None,
            span,
            name: ce.name.clone(),
            params: vec![Param::Rest("args".to_string())],
            body: std::rc::Rc::new(Statement::Block(BlockStmt {
                id: inner_id,
                span,
                body: vec![Statement::Expression(ExpressionStmt {
                    id: inner_id,
                    span,
                    expression: Box::new(Expression::Call(CallExpr {
                        id: inner_id,
                        span,
                        optional: false,
                        callee: Box::new(Expression::Super(SuperExpr { id: inner_id, span })),
                        args: vec![CallArg::Spread(Expression::Identifier(IdentifierExpr {
                            id: DEFAULT_CONSTRUCTOR_ARGS,
                            span,
                            name: "args".to_string(),
                        }))],
                    })),
                })],
            })),
            is_generator: false,
            is_async: false,
            inferred_name: false,
            is_arrow: false,
            is_method: false,
            contains_arrow: false,
        has_eval: false,
        }
    } else {
        FunctionExprData {
            class_ctor: true,
            id: synthetic_id,
            source: None,
            span,
            name: ce.name.clone(),
            params: vec![],
            body: std::rc::Rc::new(Statement::Block(BlockStmt {
                id: inner_id,
                span,
                body: vec![],
            })),
            is_generator: false,
            is_async: false,
            inferred_name: false,
            is_arrow: false,
            is_method: false,
            contains_arrow: false,
        has_eval: false,
        }
    }
}


/// `get x() {}` / `set x(v) {}` in an object literal: with the object on the
/// stack, `Object.defineProperty(object, key, { get|set, enumerable, configurable })`.
fn compile_literal_accessor(property: &ObjectProperty, ctx: &mut LowerCtx<'_>, span: Span) -> Result<(), LowerError> {
    let half = if property.kind == ObjectPropertyKind::Get { "get" } else { "set" };
    op(ctx, HirOp::Dup { span });
    match &property.key {
        ObjectPropertyKey::Static(key) => op(ctx, HirOp::LoadConst { value: HirConst::String(key.clone()), span }),
        ObjectPropertyKey::Computed(key) => {
            compile_expression(key, ctx)?;
            op(ctx, HirOp::ToPropertyKey { span });
        }
    }
    compile_expression(&property.value, ctx)?;
    names::name_function(&format!("{half} "), span, ctx);
    let function = alloc_slot(ctx);
    op(ctx, HirOp::StoreLocal { id: function, span });
    op(ctx, HirOp::NewObject { span });
    // SetProp takes [value, object] with the object on top and leaves the value.
    op(ctx, HirOp::Dup { span });
    op(ctx, HirOp::LoadLocal { id: function, span });
    op(ctx, HirOp::Swap { span });
    op(ctx, HirOp::SetProp { key: half.to_string(), span });
    op(ctx, HirOp::Pop { span });
    for flag in ["enumerable", "configurable"] {
        op(ctx, HirOp::Dup { span });
        op(ctx, HirOp::LoadConst { value: HirConst::Bool(true), span });
        op(ctx, HirOp::Swap { span });
        op(ctx, HirOp::SetProp { key: flag.to_string(), span });
        op(ctx, HirOp::Pop { span });
    }
    op(ctx, HirOp::CallBuiltin { builtin: b("Object", "defineProperty"), argc: 3, span });
    op(ctx, HirOp::Pop { span });
    Ok(())
}

fn compile_function_expr(fe: &FunctionExprData, ctx: &mut LowerCtx<'_>) -> Result<(), LowerError> {
    let explicit_static = std::mem::take(&mut ctx.next_static_home);
    let static_home = explicit_static || (std::mem::take(&mut ctx.next_is_arrow) && ctx.static_home);
    let idx = if ctx.functions.is_some() {
        let mut taken_funcs = ctx.functions.take().unwrap();
        let visible_func_index = get_func_index(ctx);
        // Its own slot comes first, so a named expression can refer to itself.
        let own = taken_funcs.len();
        taken_funcs.push(hir_placeholder());
        let own_index = ctx.functions_base + own as u32;
        let hir = compile_function_expr_to_hir(
            fe,
            &visible_func_index,
            ctx.func_expr_map,
            Some(&mut taken_funcs),
            ctx.functions_base,
            Some(visible_outer_binding_names(ctx)),
            Some(ctx.with_binding_names.clone()),
            ctx.strict,
            Some(own_index),
            static_home,
            (fe.is_arrow || fe.is_method || fe.class_ctor).then(|| ctx.super_name.clone()),
        )?;
        let nested_captures: Vec<String> = hir
            .captured_names
            .iter()
            .filter(|n| !ctx.locals.contains_key(*n))
            .cloned()
            .collect();
        let captured = hir.captured_names.clone();
        taken_funcs[own] = hir.seal();
        let computed_idx = own_index;
        ctx.functions = Some(taken_funcs);
        for cap in nested_captures {
            get_or_alloc_capture_slot(ctx, &cap);
        }
        note_closure(&captured, ctx);
        computed_idx
    } else {
        *ctx.func_expr_map.get(&fe.id).ok_or_else(|| {
            LowerError::Unsupported("function expression not in map".to_string(), Some(fe.span))
        })?
    };
    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
        value: HirConst::Function(idx),
        span: fe.span,
    });
    Ok(())
}

fn compile_function_expr_to_hir(
    fe: &FunctionExprData,
    func_index: &HashMap<String, u32>,
    func_expr_map: &HashMap<NodeId, u32>,
    functions: Option<&mut Vec<HirFunction>>,
    functions_base: u32,
    outer_binding_names: Option<OuterNames>,
    outer_with_binding_names: Option<Vec<String>>,
    inherited_strict: bool,
    self_index: Option<u32>,
    static_home: bool,
    super_name: Option<String>,
) -> Result<HirFunction, LowerError> {
    if let Statement::Later(later) = &*fe.body {
        let outer = outer_binding_names.unwrap_or_default();
        let with_names = outer_with_binding_names.unwrap_or_default();
        if functions.is_some() && with_names.is_empty() {
            let mut function = later_function(later, &fe.params, fe.span, &fe.source, &outer, inherited_strict, false);
            if let Some(chunk) = &mut function.sealed {
                chunk.given_name = fe.name.as_deref().map(Rc::from);
                chunk.no_construct = fe.is_arrow || fe.is_method;
                chunk.derived_constructor = fe.class_ctor && super_name.as_deref().is_some_and(|name| !is_no_parent(name));
                chunk.class_constructor = fe.class_ctor;
                if let Some(later) = &mut chunk.later {
                    later.names_itself = fe.name.is_some() && !fe.inferred_name;
                }
            }
            return Ok(function);
        }
        let again = read_again(later, &fe.source, fe.span)?;
        let whole = FunctionExprData { body: again.body, params: again.params, ..fe.clone() };
        return compile_function_expr_to_hir(
            &whole, func_index, func_expr_map, functions, functions_base, Some(outer), Some(with_names), inherited_strict, self_index,
            static_home, super_name,
        );
    }
    let span = fe.span;
    let function_is_strict = inherited_strict
        || match fe.body.as_ref() {
            Statement::Block(block_statement) => block_is_strict_body(&block_statement.body),
            _ => false,
        };
    let has_simple_parameter_list = fe
        .params
        .iter()
        .all(|param| matches!(param, Param::Ident(_)));
    let mut ctx = LowerCtx {
        blocks: vec![HirBlock {
            id: 0,
            ops: Vec::new(),
            terminator: HirTerminator::Return { span },
        }],
        current_block: 0,
        locals: Locals::default(),
        function_body: false,
        iteration_bindings: None,
        async_generator: false,
        static_home: false,
        next_static_home: false,
        next_is_arrow: false,
        field_inits: None,
        is_arrow: fe.is_arrow,
        chain_spine: None,
        target: None,
        chain_end_now: None,
        with_object_slots: Vec::new(),
        publishes_classes: false,
        self_name: None,
        next_slot: 0,
        return_span: span,
        func_index,
        block_func_index: None,
        func_expr_map,
        functions,
        functions_base,
        loop_stack: Vec::new(),
        switch_break_stack: Vec::new(),
        construct_exits: Vec::new(),
        finally_frames: Vec::new(),
        exception_regions: Vec::new(),
        current_loop_label: None,
        label_map: HashMap::default(),
        label_alias: HashMap::default(),
        update_old: None,
        allow_function_captures: true,
        captured_names: Vec::new(),
        outer_binding_names: outer_binding_names.unwrap_or_default(),
        with_binding_names: outer_with_binding_names.unwrap_or_default(),
        inherited_with_slot_count: 0,
        strict: function_is_strict,
        super_name: super_name.clone().unwrap_or_else(|| SUPER_NAME.to_string()),
        scalars: HashMap::default(),
        needs_init: HashSet::default(),
        head_names: Vec::new(),
        pinned: HashSet::default(),
        pending_params: Vec::new(),
        all_params: Vec::new(),
        arguments_parameter: false,
        derived_ctor: false,
        derived_exits: Vec::new(),
        derived_value: None,
        completion: None,
        typeof_probe: false,
        eval_wrapper: false,
        mapped_params: Vec::new(),
        in_field_value: false,
        body_lexical: Vec::new(),
        block_functions: false,
        in_block: false,
        annex_b: HashSet::default(),
        plain_block: false,
        wrapped_switch: None,
        global_code: false,
    };
    ctx.derived_ctor = fe.class_ctor && super_name.as_deref().is_some_and(|name| !is_no_parent(name));
    inherit_outer_aliases(&mut ctx);
    let (param_names, pattern_params) = build_param_names_and_patterns(&fe.params);
    let rest_param_index = fe.params.iter().position(|p| p.is_rest()).map(|i| i as u32);
    for name in &param_names {
        ctx.locals.insert(name.clone(), ctx.next_slot);
        ctx.next_slot += 1;
    }
    if !fe.is_arrow && !ctx.locals.contains_key("arguments") && may_use_arguments(&fe.source, fe.span) {
        ctx.locals.insert("arguments".to_string(), ctx.next_slot);
        ctx.next_slot += 1;
        ctx.mapped_params = mapped_params(&param_names, has_simple_parameter_list, function_is_strict, &fe.source, fe.span, &ctx);
    }
    if let Statement::Block(block) = fe.body.as_ref() {
        ctx.body_lexical = lexical_bindings_of(&block.body).into_iter().map(|(name, _)| name).collect();
    }
    if fe.has_eval && ctx.super_name != SUPER_NAME && !is_no_parent(&ctx.super_name) {
        load_super(&mut ctx, span);
        let slot = alloc_slot(&mut ctx);
        op(&mut ctx, HirOp::StoreLocal { id: slot, span });
        ctx.locals.insert(SUPER_HOME_NAME.to_string(), slot);
    }
    bind_this_for_arrows(&mut ctx, span, fe.contains_arrow || fe.has_eval);
    bind_new_target_for_arrows(&mut ctx, span, fe.contains_arrow || fe.has_eval);
    if fe.is_arrow && fe.has_eval {
        for name in [ARROW_THIS_NAME, NEW_TARGET_NAME, FIELD_VALUE_NAME] {
            if ctx.outer_binding_names.contains(name) {
                get_or_alloc_capture_slot(&mut ctx, name);
            }
        }
    }
    let mut hoisted_var_names = NameList::default();
    collect_hoisted_var_names_from_statement(&fe.body, &mut hoisted_var_names);
    let body_after_parameters = !has_simple_parameter_list;
    if !body_after_parameters {
        for hoisted_var_name in &hoisted_var_names.names {
            ctx.locals.slot_or_next(hoisted_var_name, &mut ctx.next_slot);
        }
        declare_block_functions(&fe.body, &param_names, &mut ctx);
    }
    for with_binding_name in ctx.with_binding_names.clone() {
        if let Some(slot) = get_or_alloc_capture_slot(&mut ctx, &with_binding_name) {
            ctx.with_object_slots.push(slot);
        }
    }
    ctx.inherited_with_slot_count = ctx.with_object_slots.len();
    if fe.has_eval {
        capture_for_eval(&mut ctx);
    }
    declare_eval_env(fe.has_eval, span, function_is_strict, &mut ctx);
    // A named function expression sees itself under its name, unless a
    // parameter or variable of that name shadows it.
    if let (Some(name), false, Some(_)) = (fe.name.as_ref(), fe.inferred_name, self_index)
        && !ctx.locals.contains_key(name)
    {
        let slot = ctx.next_slot;
        ctx.next_slot += 1;
        ctx.locals.insert(name.clone(), slot);
        ctx.self_name = Some((name.clone(), slot));
        let slot_name = ctx.locals.resolve(name).to_string();
        ctx.locals.flag(&slot_name, FIXED);
        ctx.blocks[ctx.current_block].ops.push(HirOp::LoadCallee { span });
        ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal { id: slot, span });
    }
    if let Statement::Block(body) = fe.body.as_ref()
        && let Some(Statement::Block(inits)) = body.body.first()
        && inits.id == BASE_FIELD_INITS
    {
        for init in &inits.body {
            compile_statement(init, &mut ctx)?;
        }
    }
    emit_param_preamble(&fe.params, &param_names, &pattern_params, span, &mut ctx)?;
    if body_after_parameters {
        for hoisted_var_name in &hoisted_var_names.names {
            let arguments_object = hoisted_var_name == "arguments" && !fe.is_arrow && ctx.locals.contains_key("arguments");
            if param_names.contains(hoisted_var_name) || arguments_object {
                let (from, to) = (ctx.locals[hoisted_var_name.as_str()], ctx.next_slot);
                ctx.next_slot += 1;
                op(&mut ctx, HirOp::LoadLocal { id: from, span });
                op(&mut ctx, HirOp::StoreLocal { id: to, span });
                ctx.locals.push_scope();
                ctx.locals.bind_scoped(hoisted_var_name, to);
            } else {
                ctx.locals.slot_or_next(hoisted_var_name, &mut ctx.next_slot);
            }
        }
        declare_block_functions(&fe.body, &param_names, &mut ctx);
    }
    if fe.is_generator && !has_simple_parameter_list {
        ctx.blocks[ctx.current_block].ops.push(HirOp::MakeGenerator { span });
    }
    ctx.async_generator = fe.is_async && fe.is_generator;
    ctx.static_home = static_home;
    ctx.function_body = true;
    let ended = compile_statement(&fe.body, &mut ctx)?;
    if ctx.derived_ctor
        && !ended
        && let Some(slot) = this_slot(&mut ctx)
    {
        derived::end(slot, span, &mut ctx);
    }
    ctx.blocks[ctx.current_block].terminator = terminator_for_exit(&ctx);
    if let Some((slot, this)) = ctx.derived_value
        && !ctx.derived_exits.is_empty()
    {
        let exit = new_block(&mut ctx, span);
        for block in std::mem::take(&mut ctx.derived_exits) {
            ctx.blocks[block].terminator = HirTerminator::Jump { target: exit };
        }
        ctx.current_block = exit as usize;
        op(&mut ctx, HirOp::LoadLocal { id: slot, span });
        op(&mut ctx, HirOp::LoadLocal { id: this, span });
        op(&mut ctx, HirOp::CallBuiltin { builtin: b("Class", "derivedReturn"), argc: 2, span });
        ctx.blocks[exit as usize].terminator = HirTerminator::Return { span };
    }
    settle_declarations(&mut ctx.blocks, &ctx.needs_init);
    Ok(HirFunction {
        // Only declarations are known by name to the program (and become
        // globals at top level).
        name: None,
        given_name: fe.name.as_deref().map(std::rc::Rc::from),
        params: param_names,
        is_strict: function_is_strict,
        source_span: Some((span.start.byte_offset as u32, span.end.byte_offset as u32)),
        source_text: fe.source.clone(),
        has_simple_parameter_list,
        num_locals: ctx.next_slot,
        named_locals: named_locals_from_map(&ctx.locals.slots),
        captured_names: ctx.captured_names,
        rest_param_index,
        entry_block: 0,
        blocks: ctx.blocks,
        exception_regions: ctx.exception_regions,
        is_generator: fe.is_generator,
        is_async: fe.is_async,
        length: expected_argument_count(&fe.params),
        no_construct: fe.is_arrow || fe.is_method,
        derived_constructor: ctx.derived_ctor,
        class_constructor: fe.class_ctor,
        sealed: None,
        calls_by_index: false,
    })
}

/// The hidden binding that carries `this` into arrow functions.
/// The default name of a bound superclass (see `class_super_name`).
/// The name a class's parent is bound under. It is unique to the class, so the
/// separately compiled constructors of top-level classes (which capture their
/// parent by name) never pick up another class's parent.
fn class_super_name(class: NodeId, has_parent: bool) -> String {
    if has_parent { format!("{SUPER_NAME}_class{}", class.0) } else { format!("{NO_PARENT_NAME}{}", class.0) }
}

fn is_no_parent(super_name: &str) -> bool {
    super_name.starts_with(NO_PARENT_NAME)
}

/// The binding that holds a class's constructor while its methods run, which `super.name` reads the prototypes of.
fn class_home_name(super_name: &str) -> Option<String> {
    let id = super_name.strip_prefix(&format!("{SUPER_NAME}_class")).or_else(|| super_name.strip_prefix(NO_PARENT_NAME))?;
    (!id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())).then(|| format!("__liora_class_home{id}"))
}

/// The name an object literal is bound under while its methods use `super`.
fn home_object_name(literal: NodeId) -> String {
    format!("{HOME_OBJECT_PREFIX}{}", literal.0)
}

/// `super_name` in a class without `extends`.
const NO_PARENT_NAME: &str = "__super__none";

const SUPER_NAME: &str = "__super__";
const ARROW_THIS_NAME: &str = "%this";
/// What a derived constructor made for `this` before `super()` returns: the parent builds on it.
const MADE_THIS_NAME: &str = "%made";

fn made_this(span: Span) -> Expression {
    Expression::Identifier(IdentifierExpr { id: NodeId(u32::MAX), span, name: MADE_THIS_NAME.to_string() })
}
/// A static field's initializer: `this` is the class, which lives in `ctor_slot`.
/// The initializer is compiled like an arrow that reads `this` from that slot.
fn compile_static_initializer(init: &Expression, ctor_slot: u32, ctx: &mut LowerCtx<'_>) -> Result<(), LowerError> {
    let was_arrow = std::mem::replace(&mut ctx.is_arrow, true);
    let was_strict = std::mem::replace(&mut ctx.strict, true);
    let was_static = std::mem::replace(&mut ctx.static_home, true);
    ctx.locals.push_scope();
    ctx.locals.bind_scoped(ARROW_THIS_NAME, ctor_slot);
    let was_field = std::mem::replace(&mut ctx.in_field_value, true);
    let result = compile_expression(init, ctx);
    ctx.in_field_value = was_field;
    ctx.locals.pop_scope();
    ctx.is_arrow = was_arrow;
    ctx.strict = was_strict;
    ctx.static_home = was_static;
    result
}


/// Whether a function body contains an arrow function anywhere in it.

/// After `super(...)` binds `this`, the `%this` binding that arrows read
/// must hold the new `this` too.
fn refresh_arrow_this(ctx: &mut LowerCtx<'_>, span: Span) {
    if let Some(slot) = this_slot(ctx) {
        if ctx.is_arrow {
            op(ctx, HirOp::Dup { span });
        } else {
            op(ctx, HirOp::LoadThis { span });
        }
        op(ctx, HirOp::StoreLocal { id: slot, span });
    }
}


/// Gives a non-arrow function a `%newtarget` binding holding its `new.target`,
/// so the arrow functions inside it see the same value.
fn bind_new_target_for_arrows(ctx: &mut LowerCtx<'_>, span: Span, contains_arrow: bool) {
    if ctx.is_arrow || !contains_arrow {
        return;
    }
    let slot = ctx.next_slot;
    ctx.next_slot += 1;
    ctx.locals.insert(NEW_TARGET_NAME.to_string(), slot);
    op(ctx, HirOp::LoadNewTarget { span });
    op(ctx, HirOp::StoreLocal { id: slot, span });
}

const NEW_TARGET_NAME: &str = "%newtarget";

/// Held as `true` while a field initializer is compiled, for the arrows made in it to see.
const FIELD_VALUE_NAME: &str = "%fieldvalue";

thread_local! {
    static EVAL_HOME: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    static EVAL_FIXED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Lowers direct eval code whose caller's `super` means what `flags` (`EVAL_*`) say.
pub fn script_to_hir_in(script: &Script, flags: u8, fixed: &[String]) -> Result<Vec<HirFunction>, LowerError> {
    EVAL_HOME.with(|home| home.set(flags));
    EVAL_FIXED.with(|names| *names.borrow_mut() = fixed.to_vec());
    let lowered = script_to_hir(script);
    EVAL_HOME.with(|home| home.set(0));
    EVAL_FIXED.with(|names| names.borrow_mut().clear());
    lowered
}

/// Direct eval code finds the home of `super` where the calling method keeps it.
fn bind_caller_super(ctx: &mut LowerCtx<'_>, span: Span) {
    use super::bytecode::{EVAL_HOME_OBJECT, EVAL_NO_PARENT, EVAL_STATIC_HOME, EVAL_SUPER_PROPERTY};
    let flags = EVAL_HOME.with(std::cell::Cell::get);
    if flags & EVAL_SUPER_PROPERTY == 0 {
        return;
    }
    ctx.static_home = flags & EVAL_STATIC_HOME != 0;
    if flags & EVAL_NO_PARENT != 0 {
        ctx.super_name = NO_PARENT_NAME.to_string();
        return;
    }
    let name = if flags & EVAL_HOME_OBJECT != 0 { format!("{HOME_OBJECT_PREFIX}eval") } else { format!("{SUPER_NAME}_eval") };
    compile_load_global_identifier(SUPER_HOME_NAME, span, false, ctx);
    let slot = alloc_slot(ctx);
    op(ctx, HirOp::StoreLocal { id: slot, span });
    ctx.locals.insert(name.clone(), slot);
    ctx.super_name = name;
}

/// Where a method that holds a direct eval keeps its home for the eval code.
const SUPER_HOME_NAME: &str = "%super";

/// Direct eval code takes `this` and `new.target` from the variables the calling function keeps them in.
fn bind_caller_this(ctx: &mut LowerCtx<'_>, span: Span) {
    ctx.eval_wrapper = true;
    for name in [ARROW_THIS_NAME, NEW_TARGET_NAME] {
        compile_load_global_identifier(name, span, false, ctx);
        let slot = alloc_slot(ctx);
        op(ctx, HirOp::StoreLocal { id: slot, span });
        ctx.locals.insert(name.to_string(), slot);
    }
}
/// Gives a non-arrow function a `%this` binding holding its `this`, so the
/// arrow functions inside it see that same `this` (arrows have none of their own).
fn bind_this_for_arrows(ctx: &mut LowerCtx<'_>, span: Span, contains_arrow: bool) {
    if ctx.is_arrow || !(contains_arrow || ctx.derived_ctor) {
        return;
    }
    let slot = ctx.next_slot;
    ctx.next_slot += 1;
    ctx.locals.insert(ARROW_THIS_NAME.to_string(), slot);
    if ctx.derived_ctor {
        let made = ctx.next_slot;
        ctx.next_slot += 1;
        ctx.locals.insert(MADE_THIS_NAME.to_string(), made);
        op(ctx, HirOp::LoadThis { span });
        op(ctx, HirOp::StoreLocal { id: made, span });
        op(ctx, HirOp::LoadConst { value: HirConst::Uninit, span });
        ctx.locals.flag(ARROW_THIS_NAME, UNREADY);
        ctx.pinned.insert(ARROW_THIS_NAME.to_string());
    } else {
        op(ctx, HirOp::LoadThis { span });
    }
    op(ctx, HirOp::StoreLocal { id: slot, span });
}

/// The variable that holds `this` where it is not the function's own: a derived constructor's, or an arrow's.
fn this_slot(ctx: &mut LowerCtx<'_>) -> Option<u32> {
    if let Some(&slot) = ctx.locals.get(ARROW_THIS_NAME) {
        return Some(slot);
    }
    if ctx.is_arrow && ctx.outer_binding_names.contains(ARROW_THIS_NAME) {
        return get_or_alloc_capture_slot(ctx, ARROW_THIS_NAME);
    }
    None
}

/// What a derived constructor gives back for the value on the stack.
fn derived_return(span: Span, ctx: &mut LowerCtx<'_>) {
    if !ctx.derived_ctor {
        return;
    }
    if let Some(slot) = this_slot(ctx) {
        op(ctx, HirOp::LoadLocal { id: slot, span });
        op(ctx, HirOp::CallBuiltin { builtin: b("Class", "derivedReturn"), argc: 2, span });
    }
}

fn compile_arrow_inline(af: &ArrowFunctionExpr, ctx: &mut LowerCtx<'_>) -> Result<(), LowerError> {
    let span = af.span;
    ctx.next_is_arrow = true;
    let as_fe = FunctionExprData {
        class_ctor: false,
        id: af.id,
        source: af.source.clone(),
        span,
        name: af.name.clone(),
        params: af.params.clone(),
        body: af.body.clone().into_block(span),
        is_generator: false,
        is_async: af.is_async,
        inferred_name: true,
        is_arrow: true,
        is_method: false,
        contains_arrow: false,
        has_eval: af.has_eval,
    };
    compile_function_expr(&as_fe, ctx)
}

fn compile_call_arg(arg: &CallArg, ctx: &mut LowerCtx<'_>, _span: Span) -> Result<(), LowerError> {
    match arg {
        CallArg::Expr(expr) => compile_expression(expr, ctx),
        CallArg::Spread(expr) => {
            compile_expression(expr, ctx)?;
            Ok(())
        }
    }
}

/// Leaves a new array on the stack holding `items` in order: `None` is a
/// hole, `(true, e)` spreads everything iterable `e` yields, `(false, e)`
/// is one value. Stack-neutral apart from the result.
/// Elements of an array literal that are worked out before the array is made.
const MOST_WAITING: usize = 16;

/// How many of a literal's first properties are data under different plain names.
fn plain_members(literal: &ObjectLiteralExpr) -> usize {
    if literal.properties.iter().any(uses_super) {
        return 0;
    }
    let mut keys: Vec<&str> = Vec::new();
    for property in literal.properties.iter().take(MOST_WAITING) {
        match property {
            ObjectPropertyOrSpread::Property(ObjectProperty { key: ObjectPropertyKey::Static(key), kind: ObjectPropertyKind::Data, .. })
                if key != "__proto__" && !crate::runtime::heap::shapes::has_own_rules(key) && !keys.contains(&key.as_str()) =>
            {
                keys.push(key);
            }
            _ => break,
        }
    }
    keys.len()
}

fn compile_spread_list<'e>(
    items: impl IntoIterator<Item = Option<(bool, &'e Expression)>>,
    ctx: &mut LowerCtx<'_>,
    span: Span,
) -> Result<(), LowerError> {
    op(ctx, HirOp::NewArray { span });
    for item in items {
        if let Some((false, expr)) = item {
            compile_expression(expr, ctx)?;
            op(ctx, HirOp::Append { span });
            continue;
        }
        op(ctx, HirOp::Dup { span });
        if let Some((_, expr)) = item {
            compile_expression(expr, ctx)?;
            if matches!(expr, Expression::Identifier(read) if read.id == DEFAULT_CONSTRUCTOR_ARGS) {
                op(ctx, HirOp::CallBuiltin { builtin: b("Array", "appendElements"), argc: 2, span });
                op(ctx, HirOp::Pop { span });
                continue;
            }
            push_source_text(expr, ctx, span);
            op(ctx, HirOp::CallBuiltin { builtin: b("Array", "appendSpread"), argc: 3, span });
        } else {
            // A hole only makes the array longer.
            op(ctx, HirOp::Dup { span });
            op(ctx, HirOp::GetProp { key: "length".to_string(), span });
            op(ctx, HirOp::LoadConst { value: HirConst::Int(1), span });
            op(ctx, HirOp::Add { span });
            op(ctx, HirOp::Swap { span });
            op(ctx, HirOp::SetProp { key: "length".to_string(), span });
        }
        op(ctx, HirOp::Pop { span });
    }
    Ok(())
}

/// The source text of an iterated expression as V8 names it in "is not
/// iterable" errors (`e.searchParams`), or `None` when there is no simple name.
fn source_text_of(expr: &Expression) -> Option<String> {
    match expr {
        Expression::Identifier(e) => Some(e.name.clone()),
        Expression::This(_) => Some("this".to_string()),
        Expression::Member(m) => match &m.property {
            MemberProperty::Identifier(name) => Some(format!("{}.{}", source_text_of(&m.object)?, name)),
            MemberProperty::Expression(_) => None,
        },
        _ => None,
    }
}

/// Pushes the iterated expression's name (or `undefined`) as the last argument
/// of an iterator builtin.
fn push_source_text(expr: &Expression, ctx: &mut LowerCtx<'_>, span: Span) {
    let value = match source_text_of(expr) {
        Some(text) => HirConst::String(text),
        None => HirConst::Undefined,
    };
    op(ctx, HirOp::LoadConst { value, span });
}

fn call_arg_items(args: &[CallArg]) -> impl Iterator<Item = Option<(bool, &Expression)>> {
    args.iter().map(|arg| match arg {
        CallArg::Expr(expr) => Some((false, expr)),
        CallArg::Spread(expr) => Some((true, expr)),
    })
}

fn args_has_spread(args: &[CallArg]) -> bool {
    args.iter().any(|a| matches!(a, CallArg::Spread(_)))
}

fn compile_new_with_spread(
    callee: &Expression,
    args: &[CallArg],
    ctx: &mut LowerCtx<'_>,
    span: Span,
) -> Result<(), LowerError> {
    compile_spread_list(call_arg_items(args), ctx, span)?;
    let args_array_slot = ctx.next_slot;
    ctx.next_slot += 1;
    ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
        id: args_array_slot,
        span,
    });
    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
        value: HirConst::Global("Reflect".to_string()),
        span,
    });
    ctx.blocks[ctx.current_block].ops.push(HirOp::Dup { span });
    ctx.blocks[ctx.current_block].ops.push(HirOp::GetProp {
        key: "construct".to_string(),
        span,
    });
    compile_expression(callee, ctx)?;
    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
        id: args_array_slot,
        span,
    });
    ctx.blocks[ctx.current_block]
        .ops
        .push(HirOp::CallMethod { argc: 2, span });
    Ok(())
}

/// `object.method(...args)`: the object is evaluated once, into a local of its own.
fn compile_member_call_with_spread(
    member: &MemberExpr,
    args: &[CallArg],
    chain_end: Option<HirBlockId>,
    ctx: &mut LowerCtx<'_>,
    span: Span,
) -> Result<(), LowerError> {
    compile_chain_object(&member.object, member.optional, chain_end, ctx)?;
    let slot = alloc_slot(ctx);
    op(ctx, HirOp::StoreLocal { id: slot, span });
    let name = format!("__liora_receiver_{slot}");
    ctx.locals.insert(name.clone(), slot);
    let object = Expression::Identifier(IdentifierExpr { id: NodeId(u32::MAX), span, name });
    let callee = Expression::Member(MemberExpr { object: Box::new(object.clone()), optional: false, ..member.clone() });
    compile_call_with_spread(&callee, Some(&object), args, None, ctx, span)
}

fn compile_call_with_spread(
    callee: &Expression,
    this_arg: Option<&Expression>,
    args: &[CallArg],
    chain_end: Option<HirBlockId>,
    ctx: &mut LowerCtx<'_>,
    span: Span,
) -> Result<(), LowerError> {
    let callee_slot = ctx.next_slot;
    ctx.next_slot += 1;
    compile_chain_object(callee, false, chain_end, ctx)?;
    ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
        id: callee_slot,
        span,
    });
    compile_spread_list(call_arg_items(args), ctx, span)?;
    let args_array_slot = ctx.next_slot;
    ctx.next_slot += 1;
    ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
        id: args_array_slot,
        span,
    });
    if matches!(callee, Expression::Super(_)) {
        op(ctx, HirOp::LoadLocal { id: callee_slot, span });
        op(ctx, HirOp::CallBuiltin { builtin: b("Class", "requireConstructor"), argc: 1, span });
        op(ctx, HirOp::Pop { span });
    }
    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
        value: HirConst::Global("Reflect".to_string()),
        span,
    });
    ctx.blocks[ctx.current_block].ops.push(HirOp::Dup { span });
    ctx.blocks[ctx.current_block].ops.push(HirOp::GetProp {
        key: "apply".to_string(),
        span,
    });
    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
        id: callee_slot,
        span,
    });
    if let Some(this_expr) = this_arg {
        compile_expression(this_expr, ctx)?;
    } else {
        ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
            value: HirConst::Undefined,
            span,
        });
    }
    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
        id: args_array_slot,
        span,
    });
    ctx.blocks[ctx.current_block]
        .ops
        .push(HirOp::CallMethod { argc: 3, span });
    Ok(())
}

/// Where a compound assignment to a member writes.
enum AssignTarget {
    /// A property of the object on top of the stack, which stays there.
    Named(String),
    /// A private name of the object on top of the stack, which stays there.
    Private(String),
    /// The local slots of the object and the key.
    At { object: u32, key: u32 },
    /// The local slot standing for a property of a replaced object.
    Local(u32),
}

fn load_target(target: &AssignTarget, span: Span, ctx: &mut LowerCtx<'_>) {
    match target {
        AssignTarget::Named(key) => {
            op(ctx, HirOp::Dup { span });
            op(ctx, HirOp::GetProp { key: key.clone(), span });
        }
        AssignTarget::Private(key) => {
            op(ctx, HirOp::Dup { span });
            let _ = class::read(key, span, ctx);
        }
        AssignTarget::At { object, key } => {
            op(ctx, HirOp::LoadLocal { id: *object, span });
            op(ctx, HirOp::LoadLocal { id: *key, span });
            op(ctx, HirOp::GetPropDyn { span });
        }
        AssignTarget::Local(slot) => op(ctx, HirOp::LoadLocal { id: *slot, span }),
    }
}

/// `callee?.(args)`: a nullish callee ends the chain, with its arguments not evaluated.
fn compile_optional_call(e: &CallExpr, chain_end: Option<HirBlockId>, ctx: &mut LowerCtx<'_>) -> Result<(), LowerError> {
    let span = e.span;
    let end = chain_end.unwrap_or_default();
    let this_slot = alloc_slot(ctx);
    match e.callee.as_ref() {
        Expression::Member(m) => {
            let of_super = is_super_member(m);
            if of_super {
                emit_this(ctx, span)?;
            } else {
                compile_chain_object(&m.object, m.optional, chain_end, ctx)?;
            }
            op(ctx, HirOp::StoreLocal { id: this_slot, span });
            if of_super {
                emit_super_base(ctx, m.object.span());
            } else {
                op(ctx, HirOp::LoadLocal { id: this_slot, span });
            }
            match &m.property {
                MemberProperty::Identifier(name) if class::is_private(name) => {
                    class::read(name, span, ctx)?;
                }
                MemberProperty::Identifier(name) => op(ctx, HirOp::GetProp { key: name.clone(), span }),
                MemberProperty::Expression(key) => {
                    compile_expression(key, ctx)?;
                    op(ctx, HirOp::GetPropDyn { span });
                }
            }
        }
        callee => {
            op(ctx, HirOp::LoadConst { value: HirConst::Undefined, span });
            op(ctx, HirOp::StoreLocal { id: this_slot, span });
            compile_chain_object(callee, false, chain_end, ctx)?;
        }
    }
    emit_optional_guard(ctx, e.callee.span(), end);
    op(ctx, HirOp::LoadLocal { id: this_slot, span });
    if args_has_spread(&e.args) {
        // [function, this]: `Reflect.apply(function, this, [...args])`.
        compile_spread_list(call_arg_items(&e.args), ctx, span)?;
        op(ctx, HirOp::CallBuiltin { builtin: b("Reflect", "apply"), argc: 3, span });
        return Ok(());
    }
    op(ctx, HirOp::Swap { span });
    for arg in &e.args {
        compile_call_arg(arg, ctx, span)?;
    }
    op(ctx, HirOp::CallMethod { argc: e.args.len() as u32, span });
    Ok(())
}

fn compile_logical_assign(e: &LogicalAssignExpr, ctx: &mut LowerCtx<'_>) -> Result<(), LowerError> {
    let result_slot = ctx.next_slot;
    ctx.next_slot += 1;

    // The object and the key of a member are evaluated once.
    let mut target = None;
    match e.left.as_ref() {
        Expression::Member(m) if !is_super_member(m) => {
            let object = alloc_slot(ctx);
            let key = alloc_slot(ctx);
            compile_expression(&m.object, ctx)?;
            op(ctx, HirOp::StoreLocal { id: object, span: e.span });
            match &m.property {
                MemberProperty::Identifier(name) if class::is_private(name) => {
                    op(ctx, HirOp::LoadLocal { id: object, span: e.span });
                    class::read(name, e.span, ctx)?;
                }
                MemberProperty::Identifier(name) => {
                    op(ctx, HirOp::LoadLocal { id: object, span: e.span });
                    op(ctx, HirOp::GetProp { key: name.clone(), span: e.span });
                }
                MemberProperty::Expression(name) => {
                    op(ctx, HirOp::LoadLocal { id: object, span: e.span });
                    compile_expression(name, ctx)?;
                    op(ctx, HirOp::ToPropertyKey { span: e.span });
                    op(ctx, HirOp::StoreLocal { id: key, span: e.span });
                    op(ctx, HirOp::Pop { span: e.span });
                    load_target(&AssignTarget::At { object, key }, e.span, ctx);
                }
            }
            target = Some((object, key, &m.property));
        }
        left => compile_expression(left, ctx)?,
    }
    ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
        id: result_slot,
        span: e.span,
    });

    let assign_block = ctx.blocks.len() as HirBlockId;
    ctx.blocks.push(HirBlock {
        id: assign_block,
        ops: Vec::new(),
        terminator: HirTerminator::Jump { target: 0 },
    });
    let skip_block = ctx.blocks.len() as HirBlockId;
    ctx.blocks.push(HirBlock {
        id: skip_block,
        ops: Vec::new(),
        terminator: HirTerminator::Jump { target: 0 },
    });
    let merge_block = ctx.blocks.len() as HirBlockId;
    ctx.blocks.push(HirBlock {
        id: merge_block,
        ops: Vec::new(),
        terminator: HirTerminator::Jump { target: 0 },
    });

    match e.op {
        LogicalAssignOp::Or => {
            ctx.blocks[ctx.current_block].terminator = HirTerminator::Branch {
                cond: result_slot,
                then_block: skip_block,
                else_block: assign_block,
            };
        }
        LogicalAssignOp::And => {
            ctx.blocks[ctx.current_block].terminator = HirTerminator::Branch {
                cond: result_slot,
                then_block: assign_block,
                else_block: skip_block,
            };
        }
        LogicalAssignOp::Nullish => {
            ctx.blocks[ctx.current_block].terminator = HirTerminator::BranchNullish {
                cond: result_slot,
                then_block: assign_block,
                else_block: skip_block,
            };
        }
    }

    ctx.current_block = assign_block as usize;
    compile_expression(&e.right, ctx)?;
    ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
        id: result_slot,
        span: e.span,
    });
    match (&target, e.left.as_ref()) {
        (Some((object, _, MemberProperty::Identifier(name))), _) if class::is_private(name) => {
            op(ctx, HirOp::LoadLocal { id: *object, span: e.span });
            op(ctx, HirOp::LoadLocal { id: result_slot, span: e.span });
            class::write_value(name, e.span, ctx)?;
            op(ctx, HirOp::Pop { span: e.span });
        }
        (Some((object, _, MemberProperty::Identifier(name))), _) => {
            op(ctx, HirOp::LoadLocal { id: result_slot, span: e.span });
            op(ctx, HirOp::LoadLocal { id: *object, span: e.span });
            op(ctx, HirOp::SetProp { key: name.clone(), span: e.span });
            op(ctx, HirOp::Pop { span: e.span });
        }
        (Some((object, key, _)), _) => {
            for id in [*object, *key, result_slot] {
                op(ctx, HirOp::LoadLocal { id, span: e.span });
            }
            op(ctx, HirOp::SetPropDyn { span: e.span });
            op(ctx, HirOp::Pop { span: e.span });
        }
        (None, Expression::Identifier(id)) => {
            if !self_name_store(&id.name, BindingStoreMode::AssignExisting, e.span, ctx) {
                store_identifier_from_slot_default(id, result_slot, e.span, ctx)?;
            }
        }
        (None, Expression::Member(m)) => emit_super_store(m, None, result_slot, ctx, e.span)?,
        _ => return Err(LowerError::Unsupported("logical assignment to unsupported target".to_string(), Some(e.span))),
    }
    ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump {
        target: merge_block,
    };

    ctx.current_block = skip_block as usize;
    ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump {
        target: merge_block,
    };

    ctx.current_block = merge_block as usize;
    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
        id: result_slot,
        span: e.span,
    });

    Ok(())
}

fn expr_to_binding_for_assign(expr: &Expression) -> Option<Binding> {
    crate::frontend::parser::assignment_binding(expr)
}

fn alloc_slot(ctx: &mut LowerCtx<'_>) -> u32 {
    let s = ctx.next_slot;
    ctx.next_slot += 1;
    s
}

fn new_block(ctx: &mut LowerCtx<'_>, span: Span) -> HirBlockId {
    let id = ctx.blocks.len() as HirBlockId;
    ctx.blocks.push(HirBlock {
        id,
        ops: Vec::new(),
        terminator: HirTerminator::Jump { target: id },
    });
    let _ = span;
    id
}

fn op(ctx: &mut LowerCtx<'_>, o: HirOp) {
    ctx.blocks[ctx.current_block].ops.push(o);
}

fn set_term(ctx: &mut LowerCtx<'_>, t: HirTerminator) {
    ctx.blocks[ctx.current_block].terminator = t;
}

/// Whether a variable of this code or of a function around it has this name.
fn captures_outer(name: &str, ctx: &LowerCtx<'_>) -> bool {
    ctx.allow_function_captures && ctx.outer_binding_names.contains(name) && (ctx.is_arrow || name != "arguments")
}

fn is_bound(name: &str, ctx: &LowerCtx<'_>) -> bool {
    ctx.locals.contains_key(name) || (captures_outer(name, ctx))
}

/// Whether `name` is one the engine's own globals have here.
fn is_global_name(name: &str, ctx: &LowerCtx<'_>) -> bool {
    GLOBAL_NAMES.contains(&name) && !is_bound(name, ctx)
}

/// Whether the function has no local binding that `eval` could name.
fn means_builtin_ignoring_env(name: &str, ctx: &LowerCtx<'_>) -> bool {
    !ctx.locals.contains_key(name) && !ctx.outer_binding_names.contains(name)
}

fn means_builtin(id: &IdentifierExpr, name: &str, ctx: &LowerCtx<'_>) -> bool {
    id.name == name && !is_bound(name, ctx)
}

/// Whether `compile_identifier_default` would have to look `e` up on the
/// global object at run time (or give up): no local, capture, builtin or
/// function of that name.
fn identifier_is_unbound(e: &IdentifierExpr, ctx: &mut LowerCtx<'_>) -> bool {
    e.name != "undefined"
        && !ctx.locals.contains_key(&e.name)
        && !is_global_name(&e.name, ctx)
        && !captures_outer(&e.name, ctx)
        && !get_func_index(ctx).contains_key(&e.name)
}

/// `++t` as `t = t - -1`, so captures, globals and properties are read and
/// written the way assignment does it, and `t` is made a number on the way
/// (`"1" - -1` is 2). Postfix gives back the number before the update.
/// Whether an assignment's right side starts from the value the target already holds.
fn reads_target(right: &Expression) -> bool {
    match right {
        Expression::Binary(binary) => matches!(binary.left.as_ref(), Expression::Target(_)),
        Expression::Unary(unary) => matches!(unary.op, UnaryOp::Increment | UnaryOp::Decrement) && matches!(unary.argument.as_ref(), Expression::Target(_)),
        _ => false,
    }
}

fn compile_update_as_assignment(
    p: &crate::frontend::ast::PostfixExpr,
    inc: bool,
    prefix: bool,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    use crate::frontend::ast::UnaryExpr;
    let unary = |op: UnaryOp, argument: Expression| {
        Expression::Unary(UnaryExpr { id: p.id, span: p.span, op, argument: Box::new(argument) })
    };
    let forward = if inc { UnaryOp::Increment } else { UnaryOp::Decrement };
    let updated = unary(forward, crate::frontend::parser::held_by(&p.argument, p.id));
    let assign = Expression::Assign(AssignExpr {
        id: p.id,
        span: p.span,
        left: p.argument.clone(),
        right: Box::new(updated),
    });
    if prefix {
        return compile_expression(&assign, ctx);
    }
    let old = alloc_slot(ctx);
    let outer = ctx.update_old.replace((p.id, old));
    let compiled = compile_expression(&assign, ctx);
    ctx.update_old = outer;
    compiled?;
    op(ctx, HirOp::Pop { span: p.span });
    op(ctx, HirOp::LoadLocal { id: old, span: p.span });
    Ok(())
}

fn compile_identifier_default(
    e: &IdentifierExpr,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    let func_idx = get_func_index(ctx).get(&e.name).copied();
    if e.name == "undefined" {
        op(
            ctx,
            HirOp::LoadConst {
                value: HirConst::Undefined,
                span: e.span,
            },
        );
    } else if let Some(&slot) = ctx.locals.get(&e.name) {
        let mapped = ctx.mapped_params.iter().find(|(param, _)| *param == slot).map(|&(_, index)| index);
        if !mapped.is_some_and(|index| load_mapped_param(slot, index, e.span, ctx)) {
            op(
                ctx,
                HirOp::LoadLocal {
                    id: slot,
                    span: e.span,
                },
            );
        }
        guard_read(&e.name, slot, e.span, ctx);
    } else if captures_outer(&e.name, ctx) {
        // An enclosing function's binding wins over the built-in names list.
        if let Some(slot) = get_or_alloc_capture_slot(ctx, &e.name) {
            compile_load_captured(slot, e.span, ctx);
            guard_read(&e.name, slot, e.span, ctx);
        } else {
            return Err(LowerError::Unsupported(
                format!("undefined variable '{}'", e.name),
                Some(e.span),
            ));
        }
    } else if is_global_name(&e.name, ctx) {
        op(
            ctx,
            HirOp::LoadConst {
                value: HirConst::Global(e.name.clone()),
                span: e.span,
            },
        );
    } else if captures_outer(&e.name, ctx) {
        if let Some(slot) = get_or_alloc_capture_slot(ctx, &e.name) {
            compile_load_captured(slot, e.span, ctx);
        } else {
            return Err(LowerError::Unsupported(
                format!("undefined variable '{}'", e.name),
                Some(e.span),
            ));
        }
    } else if ctx.allow_function_captures {
        compile_load_global_identifier(&e.name, e.span, true, ctx);
    } else if let Some(idx) = func_idx {
        op(
            ctx,
            HirOp::LoadConst {
                value: HirConst::Function(idx),
                span: e.span,
            },
        );
    } else {
        return Err(LowerError::Unsupported(
            format!("undefined variable '{}'", e.name),
            Some(e.span),
        ));
    }
    Ok(())
}

/// Loads a binding captured from an enclosing function. An enclosing
/// function's binding always wins over a global of the same name, even when
/// its value is `undefined`: the captured slot is the binding.
fn compile_load_captured(slot: u32, span: Span, ctx: &mut LowerCtx<'_>) {
    op(ctx, HirOp::LoadLocal { id: slot, span });
}

fn compile_load_global_identifier(
    name: &str,
    span: Span,
    throw_on_missing: bool,
    ctx: &mut LowerCtx<'_>,
) {
    if throw_on_missing {
        op(ctx, HirOp::CheckGlobal { key: name.to_string(), span });
    } else {
        op(ctx, HirOp::GlobalTarget { key: name.to_string(), mode: GlobalMode::Loose, span });
    }
    op(ctx, HirOp::GetProp { key: name.to_string(), span });
}

fn compile_identifier_without_capture_alloc(
    e: &IdentifierExpr,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    let func_idx = get_func_index(ctx).get(&e.name).copied();
    if e.name == "undefined" {
        op(
            ctx,
            HirOp::LoadConst {
                value: HirConst::Undefined,
                span: e.span,
            },
        );
    } else if let Some(&slot) = ctx.locals.get(&e.name) {
        if ctx
            .captured_names
            .iter()
            .any(|captured| captured == &e.name)
        {
            compile_load_captured(slot, e.span, ctx);
        } else {
            op(
                ctx,
                HirOp::LoadLocal {
                    id: slot,
                    span: e.span,
                },
            );
        }
        guard_read(&e.name, slot, e.span, ctx);
    } else if is_global_name(&e.name, ctx) {
        op(
            ctx,
            HirOp::LoadConst {
                value: HirConst::Global(e.name.clone()),
                span: e.span,
            },
        );
    } else if ctx.allow_function_captures
        && ctx
            .outer_binding_names.contains(&e.name)
    {
        if let Some(slot) = get_or_alloc_capture_slot(ctx, &e.name) {
            op(
                ctx,
                HirOp::LoadLocal {
                    id: slot,
                    span: e.span,
                },
            );
            guard_read(&e.name, slot, e.span, ctx);
        } else {
            return Err(LowerError::Unsupported(
                format!("undefined variable '{}'", e.name),
                Some(e.span),
            ));
        }
    } else if ctx.allow_function_captures {
        compile_load_global_identifier(&e.name, e.span, true, ctx);
    } else if let Some(idx) = func_idx {
        op(
            ctx,
            HirOp::LoadConst {
                value: HirConst::Function(idx),
                span: e.span,
            },
        );
    } else {
        return Err(LowerError::Unsupported(
            format!("undefined variable '{}'", e.name),
            Some(e.span),
        ));
    }
    Ok(())
}

fn emit_with_has_binding_check(
    with_slot: u32,
    name: &str,
    span: Span,
    ctx: &mut LowerCtx<'_>,
) -> u32 {
    let found_slot = alloc_slot(ctx);
    let blocked_slot = alloc_slot(ctx);
    let unscopables_slot = alloc_slot(ctx);
    let cond_slot = alloc_slot(ctx);

    op(
        ctx,
        HirOp::LoadLocal {
            id: with_slot,
            span,
        },
    );
    op(
        ctx,
        HirOp::LoadConst {
            value: HirConst::String(name.to_string()),
            span,
        },
    );
    op(
        ctx,
        HirOp::CallBuiltin {
            builtin: b("Proxy", "has"),
            argc: 2,
            span,
        },
    );
    op(
        ctx,
        HirOp::StoreLocal {
            id: found_slot,
            span,
        },
    );

    let has_property_block = new_block(ctx, span);
    let no_binding_block = new_block(ctx, span);
    let merge_block = new_block(ctx, span);
    set_term(
        ctx,
        HirTerminator::Branch {
            cond: found_slot,
            then_block: has_property_block,
            else_block: no_binding_block,
        },
    );

    ctx.current_block = no_binding_block as usize;
    op(
        ctx,
        HirOp::LoadConst {
            value: HirConst::Bool(false),
            span,
        },
    );
    op(
        ctx,
        HirOp::StoreLocal {
            id: cond_slot,
            span,
        },
    );
    set_term(
        ctx,
        HirTerminator::Jump {
            target: merge_block,
        },
    );

    ctx.current_block = has_property_block as usize;
    op(
        ctx,
        HirOp::LoadLocal {
            id: with_slot,
            span,
        },
    );
    op(
        ctx,
        HirOp::LoadConst {
            value: HirConst::Global("Symbol".to_string()),
            span,
        },
    );
    op(
        ctx,
        HirOp::GetProp {
            key: "unscopables".to_string(),
            span,
        },
    );
    op(
        ctx,
        HirOp::CallBuiltin {
            builtin: b("Proxy", "get"),
            argc: 2,
            span,
        },
    );
    op(
        ctx,
        HirOp::StoreLocal {
            id: unscopables_slot,
            span,
        },
    );

    op(
        ctx,
        HirOp::LoadLocal {
            id: unscopables_slot,
            span,
        },
    );
    op(
        ctx,
        HirOp::LoadConst {
            value: HirConst::String(name.to_string()),
            span,
        },
    );
    op(
        ctx,
        HirOp::CallBuiltin {
            builtin: b("Proxy", "get"),
            argc: 2,
            span,
        },
    );
    op(ctx, HirOp::Not { span });
    op(ctx, HirOp::Not { span });
    op(
        ctx,
        HirOp::StoreLocal {
            id: blocked_slot,
            span,
        },
    );
    op(
        ctx,
        HirOp::LoadLocal {
            id: blocked_slot,
            span,
        },
    );
    op(ctx, HirOp::Not { span });
    op(
        ctx,
        HirOp::StoreLocal {
            id: cond_slot,
            span,
        },
    );
    set_term(
        ctx,
        HirTerminator::Jump {
            target: merge_block,
        },
    );

    ctx.current_block = merge_block as usize;
    cond_slot
}

fn emit_with_has_property_check(
    with_slot: u32,
    name: &str,
    span: Span,
    ctx: &mut LowerCtx<'_>,
) -> u32 {
    let cond_slot = alloc_slot(ctx);

    op(
        ctx,
        HirOp::LoadLocal {
            id: with_slot,
            span,
        },
    );
    op(
        ctx,
        HirOp::LoadConst {
            value: HirConst::String(name.to_string()),
            span,
        },
    );
    op(
        ctx,
        HirOp::CallBuiltin {
            builtin: b("Proxy", "has"),
            argc: 2,
            span,
        },
    );
    op(
        ctx,
        HirOp::StoreLocal {
            id: cond_slot,
            span,
        },
    );
    cond_slot
}

fn compile_identifier_with(e: &IdentifierExpr, ctx: &mut LowerCtx<'_>) -> Result<(), LowerError> {
    if ctx.with_object_slots.len() == ctx.inherited_with_slot_count
        && owns_binding(&e.name, ctx)
    {
        return compile_identifier_without_capture_alloc(e, ctx);
    }

    let result_slot = alloc_slot(ctx);
    let merge_block = new_block(ctx, e.span);
    let with_slots = ctx.with_object_slots.clone();

    for with_slot in with_slots.iter().rev() {
        let cond_slot = emit_with_has_binding_check(*with_slot, &e.name, e.span, ctx);
        let found_block = new_block(ctx, e.span);
        let miss_block = new_block(ctx, e.span);
        set_term(
            ctx,
            HirTerminator::Branch {
                cond: cond_slot,
                then_block: found_block,
                else_block: miss_block,
            },
        );

        ctx.current_block = found_block as usize;
        let still_exists_slot = emit_with_has_property_check(*with_slot, &e.name, e.span, ctx);
        let read_block = new_block(ctx, e.span);
        let check_block = ctx.current_block;
        let deleted_block = if ctx.strict {
            miss_block
        } else {
            let gone = new_block(ctx, e.span);
            ctx.current_block = gone as usize;
            op(ctx, HirOp::LoadConst { value: HirConst::Undefined, span: e.span });
            op(ctx, HirOp::StoreLocal { id: result_slot, span: e.span });
            set_term(ctx, HirTerminator::Jump { target: merge_block });
            gone
        };
        ctx.current_block = check_block;
        set_term(
            ctx,
            HirTerminator::Branch {
                cond: still_exists_slot,
                then_block: read_block,
                else_block: deleted_block,
            },
        );

        ctx.current_block = read_block as usize;
        op(
            ctx,
            HirOp::LoadLocal {
                id: *with_slot,
                span: e.span,
            },
        );
        op(
            ctx,
            HirOp::LoadConst {
                value: HirConst::String(e.name.clone()),
                span: e.span,
            },
        );
        op(
            ctx,
            HirOp::CallBuiltin {
                builtin: b("Proxy", "get"),
                argc: 2,
                span: e.span,
            },
        );
        op(
            ctx,
            HirOp::StoreLocal {
                id: result_slot,
                span: e.span,
            },
        );
        set_term(
            ctx,
            HirTerminator::Jump {
                target: merge_block,
            },
        );

        ctx.current_block = miss_block as usize;
    }

    if std::mem::take(&mut ctx.typeof_probe) && identifier_is_unbound(e, ctx) {
        compile_load_global_identifier(&e.name, e.span, false, ctx);
    } else {
        compile_identifier_without_capture_alloc(e, ctx)?;
    }
    op(
        ctx,
        HirOp::StoreLocal {
            id: result_slot,
            span: e.span,
        },
    );
    set_term(
        ctx,
        HirTerminator::Jump {
            target: merge_block,
        },
    );

    ctx.current_block = merge_block as usize;
    op(
        ctx,
        HirOp::LoadLocal {
            id: result_slot,
            span: e.span,
        },
    );
    Ok(())
}

fn store_identifier_from_slot_default(
    id: &IdentifierExpr,
    value_slot: u32,
    span: Span,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    if with_applies(&id.name, ctx) {
        let hidden = format!("%stored{value_slot}");
        ctx.locals.insert(hidden.clone(), value_slot);
        let right = Expression::Identifier(IdentifierExpr { id: NodeId(1 << 31), span, name: hidden });
        let assign = AssignExpr { id: NodeId(1 << 31), span, left: Box::new(Expression::Identifier(id.clone())), right: Box::new(right) };
        compile_identifier_assignment_with(&assign, id, ctx)?;
        op(ctx, HirOp::Pop { span });
        return Ok(());
    }
    if let Some(&slot) = ctx.locals.get(&id.name) {
        if !guard_write(&id.name, slot, span, ctx) {
            op(ctx, HirOp::LoadLocal { id: value_slot, span });
            op(ctx, HirOp::StoreLocal { id: slot, span });
        }
    } else if captures_outer(&id.name, ctx) {
        if let Some(slot) = get_or_alloc_capture_slot(ctx, &id.name) {
            if !guard_write(&id.name, slot, span, ctx) {
                op(ctx, HirOp::LoadLocal { id: value_slot, span });
                op(ctx, HirOp::StoreLocal { id: slot, span });
            }
            return Ok(());
        }
        store_global_from_slot(id, value_slot, span, ctx);
    } else {
        store_global_from_slot(id, value_slot, span, ctx);
    }
    Ok(())
}

fn store_identifier_from_slot_without_capture_alloc(
    id: &IdentifierExpr,
    value_slot: u32,
    span: Span,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    if let Some(&slot) = ctx.locals.get(&id.name) {
        if !guard_write(&id.name, slot, span, ctx) {
            op(ctx, HirOp::LoadLocal { id: value_slot, span });
            op(ctx, HirOp::StoreLocal { id: slot, span });
        }
        return Ok(());
    }
    store_global_from_slot(id, value_slot, span, ctx);
    Ok(())
}

/// Assigns to a name no scope of the code declares: the global record's binding, else a property of
/// the global object, which sloppy code creates and strict code needs to find.
fn store_global_from_slot(id: &IdentifierExpr, value_slot: u32, span: Span, ctx: &mut LowerCtx<'_>) {
    if ctx.eval_wrapper && EVAL_FIXED.with(|names| names.borrow().contains(&id.name)) {
        if ctx.strict {
            throw_assignment_to_constant(span, ctx);
        }
        return;
    }
    op(ctx, HirOp::LoadLocal { id: value_slot, span });
    if crate::realm::global_code::initializes_lexical(id.id) {
        op(ctx, HirOp::InitGlobal { key: id.name.clone(), span });
        return;
    }
    let mode = if ctx.strict { GlobalMode::Strict } else { GlobalMode::Sloppy };
    op(ctx, HirOp::GlobalTarget { key: id.name.clone(), mode, span });
    op(ctx, HirOp::SetProp { key: id.name.clone(), span });
    op(ctx, HirOp::Pop { span });
}

fn compile_identifier_assignment_with(
    assign_expr: &AssignExpr,
    id: &IdentifierExpr,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    let with_slots = ctx.with_object_slots.clone();
    let reads_name = |expression: &Expression| matches!(expression, Expression::Identifier(left_identifier) if left_identifier.name == id.name);
    let updates = match assign_expr.right.as_ref() {
        Expression::Binary(binary_expression) => reads_name(binary_expression.left.as_ref()),
        Expression::Unary(unary) => matches!(unary.op, UnaryOp::Increment | UnaryOp::Decrement) && reads_name(unary.argument.as_ref()),
        _ => false,
    };
    // The reference is resolved before the right side runs, and keeps its object after it.
    let selected = alloc_slot(ctx);
    op(ctx, HirOp::LoadConst { value: HirConst::Int(-1), span: assign_expr.span });
    op(ctx, HirOp::StoreLocal { id: selected, span: assign_expr.span });
    let resolved = new_block(ctx, assign_expr.span);
    for (position, with_slot) in with_slots.iter().enumerate().rev() {
        // An update reads the name first, which already asks the unscopables.
        let cond_slot = if updates {
            emit_with_has_property_check(*with_slot, &id.name, assign_expr.span, ctx)
        } else {
            emit_with_has_binding_check(*with_slot, &id.name, assign_expr.span, ctx)
        };
        let found_block = new_block(ctx, assign_expr.span);
        let miss_block = new_block(ctx, assign_expr.span);
        set_term(ctx, HirTerminator::Branch { cond: cond_slot, then_block: found_block, else_block: miss_block });
        ctx.current_block = found_block as usize;
        op(ctx, HirOp::LoadConst { value: HirConst::Int(position as i64), span: assign_expr.span });
        op(ctx, HirOp::StoreLocal { id: selected, span: assign_expr.span });
        set_term(ctx, HirTerminator::Jump { target: resolved });
        ctx.current_block = miss_block as usize;
    }
    set_term(ctx, HirTerminator::Jump { target: resolved });
    ctx.current_block = resolved as usize;

    compile_expression(&assign_expr.right, ctx)?;
    let value_slot = alloc_slot(ctx);
    op(ctx, HirOp::StoreLocal { id: value_slot, span: assign_expr.span });

    let merge_block = new_block(ctx, assign_expr.span);
    let descriptor_slot = alloc_slot(ctx);
    let proxy_post_write_slot = alloc_slot(ctx);
    for (position, with_slot) in with_slots.iter().enumerate().rev() {
        let cond_slot = alloc_slot(ctx);
        op(ctx, HirOp::LoadLocal { id: selected, span: assign_expr.span });
        op(ctx, HirOp::LoadConst { value: HirConst::Int(position as i64), span: assign_expr.span });
        op(ctx, HirOp::StrictEq { span: assign_expr.span });
        op(ctx, HirOp::StoreLocal { id: cond_slot, span: assign_expr.span });
        let found_block = new_block(ctx, assign_expr.span);
        let miss_block = new_block(ctx, assign_expr.span);
        set_term(
            ctx,
            HirTerminator::Branch {
                cond: cond_slot,
                then_block: found_block,
                else_block: miss_block,
            },
        );

        ctx.current_block = found_block as usize;
        let still_exists = emit_with_has_property_check(*with_slot, &id.name, assign_expr.span, ctx);
        if ctx.strict {
            let write_block = new_block(ctx, assign_expr.span);
            let missing = new_block(ctx, assign_expr.span);
            set_term(ctx, HirTerminator::Branch { cond: still_exists, then_block: write_block, else_block: missing });
            ctx.current_block = missing as usize;
            op(ctx, HirOp::LoadConst { value: HirConst::String(format!("{} is not defined", id.name)), span: assign_expr.span });
            op(ctx, HirOp::CallBuiltin { builtin: b("Error", "ReferenceError"), argc: 1, span: assign_expr.span });
            set_term(ctx, HirTerminator::Throw { span: assign_expr.span });
            ctx.current_block = write_block as usize;
        }
        op(
            ctx,
            HirOp::LoadLocal {
                id: *with_slot,
                span: assign_expr.span,
            },
        );
        op(
            ctx,
            HirOp::LoadConst {
                value: HirConst::String(id.name.clone()),
                span: assign_expr.span,
            },
        );
        op(
            ctx,
            HirOp::LoadLocal {
                id: value_slot,
                span: assign_expr.span,
            },
        );
        op(
            ctx,
            HirOp::LoadLocal {
                id: *with_slot,
                span: assign_expr.span,
            },
        );
        op(
            ctx,
            HirOp::CallBuiltin {
                builtin: b("Proxy", "set"),
                argc: 4,
                span: assign_expr.span,
            },
        );
        op(
            ctx,
            HirOp::Pop {
                span: assign_expr.span,
            },
        );

        op(
            ctx,
            HirOp::LoadLocal {
                id: *with_slot,
                span: assign_expr.span,
            },
        );
        op(
            ctx,
            HirOp::CallBuiltin {
                builtin: b("Proxy", "isProxy"),
                argc: 1,
                span: assign_expr.span,
            },
        );
        op(
            ctx,
            HirOp::StoreLocal {
                id: proxy_post_write_slot,
                span: assign_expr.span,
            },
        );

        let proxy_followup_block = new_block(ctx, assign_expr.span);
        let no_proxy_followup_block = new_block(ctx, assign_expr.span);
        set_term(
            ctx,
            HirTerminator::Branch {
                cond: proxy_post_write_slot,
                then_block: proxy_followup_block,
                else_block: no_proxy_followup_block,
            },
        );

        ctx.current_block = proxy_followup_block as usize;
        op(
            ctx,
            HirOp::LoadLocal {
                id: *with_slot,
                span: assign_expr.span,
            },
        );
        op(
            ctx,
            HirOp::LoadConst {
                value: HirConst::String(id.name.clone()),
                span: assign_expr.span,
            },
        );
        op(
            ctx,
            HirOp::CallBuiltin {
                builtin: b("Proxy", "getOwnPropertyDescriptor"),
                argc: 2,
                span: assign_expr.span,
            },
        );
        op(
            ctx,
            HirOp::Pop {
                span: assign_expr.span,
            },
        );
        op(
            ctx,
            HirOp::NewObject {
                span: assign_expr.span,
            },
        );
        op(
            ctx,
            HirOp::StoreLocal {
                id: descriptor_slot,
                span: assign_expr.span,
            },
        );
        op(
            ctx,
            HirOp::LoadLocal {
                id: descriptor_slot,
                span: assign_expr.span,
            },
        );
        op(
            ctx,
            HirOp::LoadLocal {
                id: value_slot,
                span: assign_expr.span,
            },
        );
        op(
            ctx,
            HirOp::Swap {
                span: assign_expr.span,
            },
        );
        op(
            ctx,
            HirOp::SetProp {
                key: "value".to_string(),
                span: assign_expr.span,
            },
        );
        op(
            ctx,
            HirOp::Pop {
                span: assign_expr.span,
            },
        );
        op(
            ctx,
            HirOp::LoadLocal {
                id: *with_slot,
                span: assign_expr.span,
            },
        );
        op(
            ctx,
            HirOp::LoadConst {
                value: HirConst::String(id.name.clone()),
                span: assign_expr.span,
            },
        );
        op(
            ctx,
            HirOp::LoadLocal {
                id: descriptor_slot,
                span: assign_expr.span,
            },
        );
        op(
            ctx,
            HirOp::CallBuiltin {
                builtin: b("Proxy", "defineProperty"),
                argc: 3,
                span: assign_expr.span,
            },
        );
        op(
            ctx,
            HirOp::Pop {
                span: assign_expr.span,
            },
        );
        set_term(
            ctx,
            HirTerminator::Jump {
                target: merge_block,
            },
        );

        ctx.current_block = no_proxy_followup_block as usize;
        set_term(
            ctx,
            HirTerminator::Jump {
                target: merge_block,
            },
        );

        ctx.current_block = miss_block as usize;
    }

    store_identifier_from_slot_without_capture_alloc(id, value_slot, assign_expr.span, ctx)?;
    set_term(
        ctx,
        HirTerminator::Jump {
            target: merge_block,
        },
    );

    ctx.current_block = merge_block as usize;
    op(
        ctx,
        HirOp::LoadLocal {
            id: value_slot,
            span: assign_expr.span,
        },
    );
    Ok(())
}

/// Whether a name is looked up on the objects of `with` statements and eval variable objects first.
/// Where only variable objects of evals are in the way, a binding of the code around shadows them.
const USING_HELPER: &str = "__liora_using_";

fn with_applies(name: &str, ctx: &LowerCtx<'_>) -> bool {
    if ctx.with_object_slots.is_empty() || name.starts_with(USING_HELPER) {
        return false;
    }
    let only_env = (0..ctx.with_object_slots.len()).all(|index| is_env_binding(ctx, index));
    !(only_env && owns_binding(name, ctx))
}

/// Whether the function has a binding of this name of its own, which eval code cannot declare again.
fn owns_binding(name: &str, ctx: &LowerCtx<'_>) -> bool {
    ctx.locals.contains_key(name) && !ctx.captured_names.iter().any(|captured| captured == ctx.locals.resolve(name))
}

/// Whether the `with` object at this place is a function's eval variable object.
fn is_env_binding(ctx: &LowerCtx<'_>, index: usize) -> bool {
    ctx.with_binding_names.get(index).is_some_and(|name| name.starts_with(EVAL_ENV_PREFIX))
}

fn compile_identifier_call_with(
    call_expr: &CallExpr,
    id: &IdentifierExpr,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    let receiver_slot = alloc_slot(ctx);
    let callee_slot = alloc_slot(ctx);
    let merge_block = new_block(ctx, call_expr.span);
    let with_slots = ctx.with_object_slots.clone();

    for (with_index, with_slot) in with_slots.iter().enumerate().rev() {
        let cond_slot = emit_with_has_binding_check(*with_slot, &id.name, call_expr.span, ctx);
        let found_block = new_block(ctx, call_expr.span);
        let miss_block = new_block(ctx, call_expr.span);
        set_term(
            ctx,
            HirTerminator::Branch {
                cond: cond_slot,
                then_block: found_block,
                else_block: miss_block,
            },
        );

        ctx.current_block = found_block as usize;
        let still_exists_slot =
            emit_with_has_property_check(*with_slot, &id.name, call_expr.span, ctx);
        let read_block = new_block(ctx, call_expr.span);
        set_term(
            ctx,
            HirTerminator::Branch {
                cond: still_exists_slot,
                then_block: read_block,
                else_block: miss_block,
            },
        );

        ctx.current_block = read_block as usize;
        if is_env_binding(ctx, with_index) {
            op(ctx, HirOp::LoadConst { value: HirConst::Undefined, span: call_expr.span });
        } else {
            op(ctx, HirOp::LoadLocal { id: *with_slot, span: call_expr.span });
        }
        op(
            ctx,
            HirOp::StoreLocal {
                id: receiver_slot,
                span: call_expr.span,
            },
        );
        op(
            ctx,
            HirOp::LoadLocal {
                id: *with_slot,
                span: call_expr.span,
            },
        );
        op(
            ctx,
            HirOp::LoadConst {
                value: HirConst::String(id.name.clone()),
                span: call_expr.span,
            },
        );
        op(
            ctx,
            HirOp::CallBuiltin {
                builtin: b("Proxy", "get"),
                argc: 2,
                span: call_expr.span,
            },
        );
        op(
            ctx,
            HirOp::StoreLocal {
                id: callee_slot,
                span: call_expr.span,
            },
        );
        set_term(
            ctx,
            HirTerminator::Jump {
                target: merge_block,
            },
        );

        ctx.current_block = miss_block as usize;
    }

    op(
        ctx,
        HirOp::LoadConst {
            value: HirConst::Undefined,
            span: call_expr.span,
        },
    );
    op(
        ctx,
        HirOp::StoreLocal {
            id: receiver_slot,
            span: call_expr.span,
        },
    );
    compile_identifier_without_capture_alloc(id, ctx)?;
    op(
        ctx,
        HirOp::StoreLocal {
            id: callee_slot,
            span: call_expr.span,
        },
    );
    set_term(
        ctx,
        HirTerminator::Jump {
            target: merge_block,
        },
    );

    ctx.current_block = merge_block as usize;
    op(
        ctx,
        HirOp::LoadLocal {
            id: receiver_slot,
            span: call_expr.span,
        },
    );
    op(
        ctx,
        HirOp::LoadLocal {
            id: callee_slot,
            span: call_expr.span,
        },
    );
    for arg in &call_expr.args {
        compile_call_arg(arg, ctx, call_expr.span)?;
    }
    op(
        ctx,
        HirOp::CallMethod {
            argc: call_expr.args.len() as u32,
            span: call_expr.span,
        },
    );
    Ok(())
}

/// `delete name` where no `with` object has the name: a variable cannot be deleted, a global property can.
fn delete_unqualified(id: &IdentifierExpr, span: Span, ctx: &mut LowerCtx<'_>) {
    if is_bound(&id.name, ctx) {
        op(ctx, HirOp::LoadConst { value: HirConst::Bool(false), span });
    } else {
        op(ctx, HirOp::GlobalTarget { key: id.name.clone(), mode: GlobalMode::Delete, span });
        op(ctx, HirOp::LoadConst { value: HirConst::String(id.name.clone()), span });
        op(ctx, HirOp::Delete { span });
    }
}

fn compile_identifier_delete_with(id: &IdentifierExpr, span: Span, ctx: &mut LowerCtx<'_>) {
    let result_slot = alloc_slot(ctx);
    let merge_block = new_block(ctx, span);
    let with_slots = ctx.with_object_slots.clone();

    for with_slot in with_slots.iter().rev() {
        let cond_slot = emit_with_has_binding_check(*with_slot, &id.name, span, ctx);
        let found_block = new_block(ctx, span);
        let miss_block = new_block(ctx, span);
        set_term(
            ctx,
            HirTerminator::Branch {
                cond: cond_slot,
                then_block: found_block,
                else_block: miss_block,
            },
        );

        ctx.current_block = found_block as usize;
        op(
            ctx,
            HirOp::LoadLocal {
                id: *with_slot,
                span,
            },
        );
        op(
            ctx,
            HirOp::LoadConst {
                value: HirConst::String(id.name.clone()),
                span,
            },
        );
        op(ctx, HirOp::Delete { span });
        op(
            ctx,
            HirOp::StoreLocal {
                id: result_slot,
                span,
            },
        );
        set_term(
            ctx,
            HirTerminator::Jump {
                target: merge_block,
            },
        );

        ctx.current_block = miss_block as usize;
    }

    delete_unqualified(id, span, ctx);
    op(
        ctx,
        HirOp::StoreLocal {
            id: result_slot,
            span,
        },
    );
    set_term(
        ctx,
        HirTerminator::Jump {
            target: merge_block,
        },
    );

    ctx.current_block = merge_block as usize;
    op(
        ctx,
        HirOp::LoadLocal {
            id: result_slot,
            span,
        },
    );
}

/// Lowers an expression. An optional chain (`a?.b.c()`) gets one end block:
/// a link that finds `null` or `undefined` jumps there with `undefined`, so
/// the rest of the chain is skipped, not evaluated on `undefined`.
/// The callee as V8 would name it in "is not a function": `a.b.c`, `this.x`,
/// and `(intermediate value)` for anything that is not a name chain.
fn callee_text(expr: &Expression) -> String {
    const MAX: usize = 40;
    fn render(expr: &Expression) -> String {
        match expr {
            Expression::Identifier(id) => id.name.clone(),
            Expression::This(_) => "this".to_string(),
            Expression::Super(_) => "super".to_string(),
            Expression::Member(m) => {
                let object = render(&m.object);
                match &m.property {
                    MemberProperty::Identifier(name) => format!("{object}.{}", crate::frontend::ast::private_source_name(name)),
                    MemberProperty::Expression(_) => format!("{object}[...]"),
                }
            }
            _ => "(intermediate value)".to_string(),
        }
    }
    let text = render(expr);
    if text.chars().count() > MAX {
        let head: String = text.chars().take(MAX - 3).collect();
        format!("{head}...")
    } else {
        text
    }
}

/// Puts a `CalleeName` marker before the outermost call op the expression
/// emitted into `block` (from op index `start` on), so the call's pc is named.
fn name_last_call(ctx: &mut LowerCtx<'_>, block: usize, start: usize, span: Span, text: String) {
    // The outermost call may sit in a block the expression opened (an
    // optional chain's end, a conditional's join): search from `block` on.
    let mut found: Option<(usize, usize)> = None;
    for index in block..ctx.blocks.len() {
        let from = if index == block { start } else { 0 };
        for (at, op) in ctx.blocks[index].ops.iter().enumerate().skip(from) {
            if matches!(
                op,
                HirOp::Call { .. } | HirOp::CallMethod { .. } | HirOp::New { .. } | HirOp::NewMethod { .. }
            ) {
                found = Some((index, at));
            }
        }
    }
    if let Some((index, at)) = found {
        ctx.blocks[index].ops.insert(at, HirOp::CalleeName { text, span });
    }
}

fn compile_expression(expr: &Expression, ctx: &mut LowerCtx<'_>) -> Result<(), LowerError> {
    if crate::runtime::stack::is_low() {
        return Err(LowerError::Unsupported("expression nests too deeply".to_string(), Some(expr.span())));
    }
    let spine = ctx.chain_spine.take();
    let inherited = match (spine, chain_node_id(expr)) {
        (Some((id, end)), Some(node)) if id == node => Some(end),
        _ => None,
    };
    let owned = inherited.is_none() && chain_node_id(expr).is_some() && has_optional_link(expr);
    let end = match inherited {
        Some(end) => Some(end),
        None if owned => Some(new_chain_block(ctx)),
        None => None,
    };
    ctx.chain_end_now = end;
    let call_mark = match expr {
        Expression::Call(e) => Some((ctx.current_block, ctx.blocks[ctx.current_block].ops.len(), e.span, callee_text(&e.callee))),
        _ => None,
    };
    compile_expression_inner(expr, ctx)?;
    if let Some((block, start, span, text)) = call_mark {
        name_last_call(ctx, block, start, span, text);
    }
    ctx.chain_end_now = None;
    if owned {
        let end = end.unwrap_or_default();
        ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump { target: end };
        ctx.current_block = end as usize;
    }
    Ok(())
}

/// The node id of a member or call, the expressions that can form a chain.
fn chain_node_id(expr: &Expression) -> Option<NodeId> {
    match expr {
        Expression::Member(e) => Some(e.id),
        Expression::Call(e) => Some(e.id),
        _ => None,
    }
}

/// Whether a member/call chain has an optional link along its object or callee spine.
fn has_optional_link(expr: &Expression) -> bool {
    match expr {
        Expression::Member(e) => e.optional || has_optional_link(&e.object),
        Expression::Call(e) => e.optional || has_optional_link(&e.callee),
        _ => false,
    }
}

/// A fresh block for the end of an optional chain.
fn new_chain_block(ctx: &mut LowerCtx<'_>) -> HirBlockId {
    let id = ctx.blocks.len() as HirBlockId;
    ctx.blocks.push(HirBlock {
        id,
        ops: Vec::new(),
        terminator: HirTerminator::Jump { target: 0 },
    });
    id
}

/// Compiles the object of a member or call. Within an optional chain the
/// object links to the chain's end; an optional link tests it for nullish.
fn compile_chain_object(
    object: &Expression,
    optional: bool,
    chain_end: Option<HirBlockId>,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    if let (Some(end), Some(node)) = (chain_end, chain_node_id(object)) {
        ctx.chain_spine = Some((node, end));
    }
    compile_expression(object, ctx)?;
    if optional {
        let end = chain_end.unwrap_or_default();
        emit_optional_guard(ctx, object.span(), end);
    }
    Ok(())
}

/// With the object on the stack, an optional link: nullish jumps to the chain's
/// end with `undefined`; otherwise the object stays on the stack for the access.
fn emit_optional_guard(ctx: &mut LowerCtx<'_>, span: Span, end: HirBlockId) {
    let obj_slot = ctx.next_slot;
    ctx.next_slot += 1;
    ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal { id: obj_slot, span });
    let nullish_block = ctx.blocks.len() as HirBlockId;
    ctx.blocks.push(HirBlock {
        id: nullish_block,
        ops: vec![HirOp::LoadConst { value: HirConst::Undefined, span }],
        terminator: HirTerminator::Jump { target: end },
    });
    let prop_block = ctx.blocks.len() as HirBlockId;
    ctx.blocks.push(HirBlock {
        id: prop_block,
        ops: Vec::new(),
        terminator: HirTerminator::Jump { target: 0 },
    });
    ctx.blocks[ctx.current_block].terminator = HirTerminator::BranchNullish {
        cond: obj_slot,
        then_block: nullish_block,
        else_block: prop_block,
    };
    ctx.current_block = prop_block as usize;
    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal { id: obj_slot, span });
}

fn compile_expression_inner(expr: &Expression, ctx: &mut LowerCtx<'_>) -> Result<(), LowerError> {
    let chain_end = ctx.chain_end_now.take();
    let func_index = get_func_index(ctx);
    match expr {
        Expression::Literal(e) => match &e.value {
            LiteralValue::RegExp { pattern, flags } => {
                ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
                    value: HirConst::String(crate::runtime::js_str::lone::escape_plain(pattern).into_owned()),
                    span: e.span,
                });
                ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
                    value: HirConst::String(flags.clone()),
                    span: e.span,
                });
                ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                    builtin: b("RegExp", "create"),
                    argc: 2,
                    span: e.span,
                });
            }
            _ => {
                let value = match &e.value {
                    LiteralValue::Int(n) => HirConst::Int(*n),
                    LiteralValue::Number(n) => HirConst::Float(*n),
                    LiteralValue::BigInt(s) => HirConst::BigInt(s.clone()),
                    LiteralValue::True => HirConst::Bool(true),
                    LiteralValue::False => HirConst::Bool(false),
                    LiteralValue::Null => HirConst::Null,
                    LiteralValue::String(s) => HirConst::String(s.clone()),
                    LiteralValue::RegExp { .. } => unreachable!(),
                };
                ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
                    value,
                    span: e.span,
                });
            }
        },
        Expression::This(e) => {
            let lexical = ctx.derived_ctor
                || ctx.eval_wrapper
                || (ctx.is_arrow
                    && (ctx.locals.contains_key(ARROW_THIS_NAME)
                        || ctx.outer_binding_names.contains(ARROW_THIS_NAME)));
            if lexical {
                let this_name = IdentifierExpr {
                    id: e.id,
                    span: e.span,
                    name: ARROW_THIS_NAME.to_string(),
                };
                compile_identifier_default(&this_name, ctx)?;
            } else {
                ctx.blocks[ctx.current_block]
                    .ops
                    .push(HirOp::LoadThis { span: e.span });
            }
        }
        Expression::Identifier(e) => {
            if !with_applies(&e.name, ctx) {
                compile_identifier_default(e, ctx)?;
            } else {
                compile_identifier_with(e, ctx)?;
            }
        }
        Expression::Binary(e) => match e.op {
            BinaryOp::In if matches!(e.left.as_ref(), Expression::Literal(LiteralExpr { value: LiteralValue::String(name), .. }) if class::is_private(name)) => {
                let Expression::Literal(LiteralExpr { value: LiteralValue::String(name), .. }) = e.left.as_ref() else { unreachable!() };
                class::compile_in(name, &e.right, e.span, ctx)?;
            }
            BinaryOp::LogicalAnd => {
                let result_slot = ctx.next_slot;
                ctx.next_slot += 1;
                compile_expression(&e.left, ctx)?;
                ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                    id: result_slot,
                    span: e.span,
                });
                let else_id = ctx.blocks.len() as HirBlockId;
                ctx.blocks.push(HirBlock {
                    id: else_id,
                    ops: Vec::new(),
                    terminator: HirTerminator::Jump { target: 0 },
                });
                let right_id = ctx.blocks.len() as HirBlockId;
                ctx.blocks.push(HirBlock {
                    id: right_id,
                    ops: Vec::new(),
                    terminator: HirTerminator::Jump { target: 0 },
                });
                let merge_id = ctx.blocks.len() as HirBlockId;
                ctx.blocks.push(HirBlock {
                    id: merge_id,
                    ops: Vec::new(),
                    terminator: HirTerminator::Jump { target: 0 },
                });
                ctx.blocks[ctx.current_block].terminator = HirTerminator::Branch {
                    cond: result_slot,
                    then_block: right_id,
                    else_block: else_id,
                };
                ctx.current_block = right_id as usize;
                compile_expression(&e.right, ctx)?;
                ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                    id: result_slot,
                    span: e.span,
                });
                ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump { target: merge_id };
                ctx.current_block = else_id as usize;
                ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump { target: merge_id };
                ctx.current_block = merge_id as usize;
                ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
                    id: result_slot,
                    span: e.span,
                });
            }
            BinaryOp::LogicalOr => {
                let result_slot = ctx.next_slot;
                ctx.next_slot += 1;
                compile_expression(&e.left, ctx)?;
                ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                    id: result_slot,
                    span: e.span,
                });
                let else_id = ctx.blocks.len() as HirBlockId;
                ctx.blocks.push(HirBlock {
                    id: else_id,
                    ops: Vec::new(),
                    terminator: HirTerminator::Jump { target: 0 },
                });
                let right_id = ctx.blocks.len() as HirBlockId;
                ctx.blocks.push(HirBlock {
                    id: right_id,
                    ops: Vec::new(),
                    terminator: HirTerminator::Jump { target: 0 },
                });
                let merge_id = ctx.blocks.len() as HirBlockId;
                ctx.blocks.push(HirBlock {
                    id: merge_id,
                    ops: Vec::new(),
                    terminator: HirTerminator::Jump { target: 0 },
                });
                ctx.blocks[ctx.current_block].terminator = HirTerminator::Branch {
                    cond: result_slot,
                    then_block: right_id,
                    else_block: else_id,
                };
                ctx.current_block = right_id as usize;
                ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump { target: merge_id };
                ctx.current_block = else_id as usize;
                compile_expression(&e.right, ctx)?;
                ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                    id: result_slot,
                    span: e.span,
                });
                ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump { target: merge_id };
                ctx.current_block = merge_id as usize;
                ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
                    id: result_slot,
                    span: e.span,
                });
            }
            BinaryOp::NullishCoalescing => {
                let result_slot = ctx.next_slot;
                ctx.next_slot += 1;
                compile_expression(&e.left, ctx)?;
                ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                    id: result_slot,
                    span: e.span,
                });
                let else_id = ctx.blocks.len() as HirBlockId;
                ctx.blocks.push(HirBlock {
                    id: else_id,
                    ops: Vec::new(),
                    terminator: HirTerminator::Jump { target: 0 },
                });
                let right_id = ctx.blocks.len() as HirBlockId;
                ctx.blocks.push(HirBlock {
                    id: right_id,
                    ops: Vec::new(),
                    terminator: HirTerminator::Jump { target: 0 },
                });
                let merge_id = ctx.blocks.len() as HirBlockId;
                ctx.blocks.push(HirBlock {
                    id: merge_id,
                    ops: Vec::new(),
                    terminator: HirTerminator::Jump { target: 0 },
                });
                ctx.blocks[ctx.current_block].terminator = HirTerminator::BranchNullish {
                    cond: result_slot,
                    then_block: right_id,
                    else_block: else_id,
                };
                ctx.current_block = right_id as usize;
                compile_expression(&e.right, ctx)?;
                ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                    id: result_slot,
                    span: e.span,
                });
                ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump { target: merge_id };
                ctx.current_block = else_id as usize;
                ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump { target: merge_id };
                ctx.current_block = merge_id as usize;
                ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
                    id: result_slot,
                    span: e.span,
                });
            }
            BinaryOp::Comma => {
                compile_expression(&e.left, ctx)?;
                ctx.blocks[ctx.current_block]
                    .ops
                    .push(HirOp::Pop { span: e.span });
                compile_expression(&e.right, ctx)?;
            }
            _ => {
                compile_expression(&e.left, ctx)?;
                compile_expression(&e.right, ctx)?;
                match e.op {
                    BinaryOp::Concat => ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::Concat { span: e.span }),
                    BinaryOp::Add => ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::Add { span: e.span }),
                    BinaryOp::Sub => ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::Sub { span: e.span }),
                    BinaryOp::Mul => ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::Mul { span: e.span }),
                    BinaryOp::Div => ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::Div { span: e.span }),
                    BinaryOp::Mod => ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::Mod { span: e.span }),
                    BinaryOp::Pow => ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::Pow { span: e.span }),
                    BinaryOp::Lt => ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::Lt { span: e.span }),
                    BinaryOp::Lte => ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::Lte { span: e.span }),
                    BinaryOp::Gt => ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::Gt { span: e.span }),
                    BinaryOp::Gte => ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::Gte { span: e.span }),
                    BinaryOp::StrictEq => ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::StrictEq { span: e.span }),
                    BinaryOp::StrictNotEq => ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::StrictNotEq { span: e.span }),
                    BinaryOp::LeftShift => ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::LeftShift { span: e.span }),
                    BinaryOp::RightShift => ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::RightShift { span: e.span }),
                    BinaryOp::UnsignedRightShift => ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::UnsignedRightShift { span: e.span }),
                    BinaryOp::BitwiseAnd => ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::BitwiseAnd { span: e.span }),
                    BinaryOp::BitwiseOr => ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::BitwiseOr { span: e.span }),
                    BinaryOp::BitwiseXor => ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::BitwiseXor { span: e.span }),
                    BinaryOp::Instanceof => {
                        // `instanceofOp` may invoke `Symbol.hasInstance`; its result is coerced to a boolean.
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Global", "instanceofOp"),
                            argc: 2,
                            span: e.span,
                        });
                        ctx.blocks[ctx.current_block].ops.push(HirOp::Not { span: e.span });
                        ctx.blocks[ctx.current_block].ops.push(HirOp::Not { span: e.span });
                    }
                    BinaryOp::In => ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::In { span: e.span }),
                    BinaryOp::Comma => unreachable!("Comma handled in outer match"),
                    BinaryOp::Eq => ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::Eq { span: e.span }),
                    BinaryOp::NotEq => ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::NotEq { span: e.span }),
                    BinaryOp::LogicalAnd | BinaryOp::LogicalOr | BinaryOp::NullishCoalescing => {
                        unreachable!("logical ops handled in outer match")
                    }
                }
            }
        },
        Expression::Conditional(e) => {
            let result_slot = ctx.next_slot;
            ctx.next_slot += 1;
            compile_expression(&e.condition, ctx)?;
            ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                id: result_slot,
                span: e.span,
            });
            let else_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock {
                id: else_id,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });
            let then_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock {
                id: then_id,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });
            let merge_id = ctx.blocks.len() as HirBlockId;
            ctx.blocks.push(HirBlock {
                id: merge_id,
                ops: Vec::new(),
                terminator: HirTerminator::Jump { target: 0 },
            });
            ctx.blocks[ctx.current_block].terminator = HirTerminator::Branch {
                cond: result_slot,
                then_block: then_id,
                else_block: else_id,
            };
            ctx.current_block = then_id as usize;
            compile_expression(&e.then_expr, ctx)?;
            ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                id: result_slot,
                span: e.span,
            });
            ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump { target: merge_id };
            ctx.current_block = else_id as usize;
            compile_expression(&e.else_expr, ctx)?;
            ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                id: result_slot,
                span: e.span,
            });
            ctx.blocks[ctx.current_block].terminator = HirTerminator::Jump { target: merge_id };
            ctx.current_block = merge_id as usize;
            ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
                id: result_slot,
                span: e.span,
            });
        }
        Expression::Unary(e) => match e.op {
            // `+x` is ToNumber(x): `x * 1` converts the same way (and keeps
            // integers integers).
            UnaryOp::Plus => {
                compile_expression(&e.argument, ctx)?;
                op(ctx, HirOp::UnaryPlus { span: e.span });
            }
            UnaryOp::Minus => {
                if let Expression::Literal(lit) = e.argument.as_ref()
                    && let LiteralValue::BigInt(s) = &lit.value
                {
                    let negated = if s.starts_with('-') {
                        s[1..].to_string()
                    } else if s.bytes().all(|b| b == b'0') {
                        s.clone()
                    } else {
                        format!("-{}", s)
                    };
                    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
                        value: HirConst::BigInt(negated),
                        span: e.span,
                    });
                    return Ok(());
                }
                compile_expression(&e.argument, ctx)?;
                op(ctx, HirOp::Negate { span: e.span });
            }
            UnaryOp::Increment | UnaryOp::Decrement => {
                compile_expression(&e.argument, ctx)?;
                if let Some((_, old)) = ctx.update_old.take_if(|(id, _)| *id == e.id) {
                    op(ctx, HirOp::ToNumeric { span: e.span });
                    op(ctx, HirOp::Dup { span: e.span });
                    op(ctx, HirOp::StoreLocal { id: old, span: e.span });
                }
                op(ctx, if e.op == UnaryOp::Increment { HirOp::Increment { span: e.span } } else { HirOp::Decrement { span: e.span } });
            }
            UnaryOp::LogicalNot => {
                compile_expression(&e.argument, ctx)?;
                ctx.blocks[ctx.current_block]
                    .ops
                    .push(HirOp::Not { span: e.span });
            }
            UnaryOp::BitwiseNot => {
                compile_expression(&e.argument, ctx)?;
                ctx.blocks[ctx.current_block]
                    .ops
                    .push(HirOp::BitwiseNot { span: e.span });
            }
            UnaryOp::Typeof => {
                // `typeof name` on a name bound nowhere is "undefined", not a
                // ReferenceError: read it off the global object without throwing.
                match e.argument.as_ref() {
                    Expression::Identifier(id)
                        if !with_applies(&id.name, ctx) && identifier_is_unbound(id, ctx) =>
                    {
                        compile_load_global_identifier(&id.name, id.span, false, ctx);
                    }
                    Expression::Identifier(_) => {
                        ctx.typeof_probe = true;
                        let compiled = compile_expression(&e.argument, ctx);
                        ctx.typeof_probe = false;
                        compiled?;
                    }
                    _ => compile_expression(&e.argument, ctx)?,
                }
                ctx.blocks[ctx.current_block]
                    .ops
                    .push(HirOp::Typeof { span: e.span });
            }
            UnaryOp::Void => {
                compile_expression(&e.argument, ctx)?;
                ctx.blocks[ctx.current_block]
                    .ops
                    .push(HirOp::Pop { span: e.span });
                ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
                    value: HirConst::Undefined,
                    span: e.span,
                });
            }
            UnaryOp::Delete => {
                if let Expression::Identifier(id) = e.argument.as_ref()
                    && with_applies(&id.name, ctx)
                {
                    compile_identifier_delete_with(id, e.span, ctx);
                } else if let Expression::Member(m) = e.argument.as_ref()
                    && is_super_member(m)
                {
                    emit_this(ctx, e.span)?;
                    op(ctx, HirOp::Pop { span: e.span });
                    if let MemberProperty::Expression(key) = &m.property {
                        compile_expression(key, ctx)?;
                        op(ctx, HirOp::Pop { span: e.span });
                    }
                    op(ctx, HirOp::LoadConst { value: HirConst::String("Unsupported reference to 'super'".to_string()), span: e.span });
                    op(ctx, HirOp::CallBuiltin { builtin: b("Error", "ReferenceError"), argc: 1, span: e.span });
                    set_term(ctx, HirTerminator::Throw { span: e.span });
                    let next = new_block(ctx, e.span);
                    ctx.current_block = next as usize;
                    op(ctx, HirOp::LoadConst { value: HirConst::Bool(true), span: e.span });
                } else if let Expression::Member(m) = e.argument.as_ref() {
                    // A chain that ends early deletes nothing, which is `true`.
                    let ends = has_optional_link(&e.argument).then(|| (new_chain_block(ctx), new_chain_block(ctx)));
                    compile_chain_object(&m.object, m.optional, ends.map(|(early, _)| early), ctx)?;
                    match &m.property {
                        MemberProperty::Identifier(k) => {
                            ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
                                value: HirConst::String(k.clone()),
                                span: e.span,
                            });
                        }
                        MemberProperty::Expression(k) => compile_expression(k, ctx)?,
                    }
                    ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::Delete { span: e.span });
                    if let Some((early, end)) = ends {
                        set_term(ctx, HirTerminator::Jump { target: end });
                        ctx.current_block = early as usize;
                        op(ctx, HirOp::Pop { span: e.span });
                        op(ctx, HirOp::LoadConst { value: HirConst::Bool(true), span: e.span });
                        set_term(ctx, HirTerminator::Jump { target: end });
                        ctx.current_block = end as usize;
                    }
                } else if let Expression::Identifier(id) = e.argument.as_ref() {
                    delete_unqualified(id, e.span, ctx);
                } else {
                    compile_expression(&e.argument, ctx)?;
                    ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::Pop { span: e.span });
                    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
                        value: HirConst::Bool(true),
                        span: e.span,
                    });
                }
            }
        },
        Expression::PrefixIncrement(p) | Expression::PrefixDecrement(p) => {
            let inc = matches!(expr, Expression::PrefixIncrement(_));
            match p.argument.as_ref() {
                Expression::Identifier(id) => {
                    let Some(&slot) = ctx.locals.get(&id.name).filter(|_| !is_guarded(&id.name, ctx) && !with_applies(&id.name, ctx)) else {
                        return compile_update_as_assignment(p, inc, true, ctx);
                    };
                    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
                        id: slot,
                        span: p.span,
                    });
                    ctx.blocks[ctx.current_block]
                        .ops
                        .push(if inc { HirOp::Increment { span: p.span } } else { HirOp::Decrement { span: p.span } });
                    ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::Dup { span: p.span });
                    ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                        id: slot,
                        span: p.span,
                    });
                }
                _ => return compile_update_as_assignment(p, inc, true, ctx),
            }
        }
        Expression::PostfixIncrement(p) | Expression::PostfixDecrement(p) => {
            let inc = matches!(expr, Expression::PostfixIncrement(_));
            match p.argument.as_ref() {
                Expression::Identifier(id) => {
                    let Some(&slot) = ctx.locals.get(&id.name).filter(|_| !is_guarded(&id.name, ctx) && !with_applies(&id.name, ctx)) else {
                        return compile_update_as_assignment(p, inc, false, ctx);
                    };
                    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
                        id: slot,
                        span: p.span,
                    });
                    ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::ToNumeric { span: p.span });
                    ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::Dup { span: p.span });
                    ctx.blocks[ctx.current_block]
                        .ops
                        .push(if inc { HirOp::Increment { span: p.span } } else { HirOp::Decrement { span: p.span } });
                    ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                        id: slot,
                        span: p.span,
                    });
                }
                _ => return compile_update_as_assignment(p, inc, false, ctx),
            }
        }
        Expression::Assign(e) => match e.left.as_ref() {
            Expression::Identifier(id) => {
                if !with_applies(&id.name, ctx) {
                    compile_expression(&e.right, ctx)?;
                    let value_slot = alloc_slot(ctx);
                    op(
                        ctx,
                        HirOp::StoreLocal {
                            id: value_slot,
                            span: e.span,
                        },
                    );
                    if !self_name_store(&id.name, BindingStoreMode::AssignExisting, e.span, ctx) {
                        store_identifier_from_slot_default(id, value_slot, e.span, ctx)?;
                    }
                    op(
                        ctx,
                        HirOp::LoadLocal {
                            id: value_slot,
                            span: e.span,
                        },
                    );
                } else {
                    compile_identifier_assignment_with(e, id, ctx)?;
                }
            }
            Expression::Member(m) if is_super_member(m) => {
                guard_super_this(&m.property, ctx, e.span)?;
                let key_slot = match &m.property {
                    MemberProperty::Expression(key) => {
                        compile_expression(key, ctx)?;
                        let slot = alloc_slot(ctx);
                        op(ctx, HirOp::StoreLocal { id: slot, span: e.span });
                        Some(slot)
                    }
                    MemberProperty::Identifier(_) => None,
                };
                compile_expression(&e.right, ctx)?;
                let value_slot = alloc_slot(ctx);
                op(ctx, HirOp::StoreLocal { id: value_slot, span: e.span });
                emit_super_store(m, key_slot, value_slot, ctx, e.span)?;
                op(ctx, HirOp::LoadLocal { id: value_slot, span: e.span });
            }
            Expression::Member(m) if scalar_slot(m, ctx).is_some() => {
                let slot = scalar_slot(m, ctx).unwrap_or_default();
                if reads_target(&e.right) {
                    ctx.target = Some(AssignTarget::Local(slot));
                }
                compile_expression(&e.right, ctx)?;
                op(ctx, HirOp::Dup { span: e.span });
                op(ctx, HirOp::StoreLocal { id: slot, span: e.span });
            }
            Expression::Member(m) => {
                compile_expression(&m.object, ctx)?;
                let compound = reads_target(&e.right);
                match &m.property {
                    MemberProperty::Identifier(key) if class::is_private(key) => {
                        if compound {
                            ctx.target = Some(AssignTarget::Private(key.clone()));
                        }
                        compile_expression(&e.right, ctx)?;
                        class::write_value(key, e.span, ctx)?;
                    }
                    MemberProperty::Identifier(key) => {
                        if compound {
                            ctx.target = Some(AssignTarget::Named(key.clone()));
                        }
                        compile_expression(&e.right, ctx)?;
                        ctx.blocks[ctx.current_block]
                            .ops
                            .push(HirOp::Swap { span: e.span });
                        ctx.blocks[ctx.current_block].ops.push(HirOp::SetProp {
                            key: key.clone(),
                            span: e.span,
                        });
                    }
                    MemberProperty::Expression(key_expr) => {
                        let obj_slot = alloc_slot(ctx);
                        let key_slot = alloc_slot(ctx);
                        op(
                            ctx,
                            HirOp::StoreLocal {
                                id: obj_slot,
                                span: e.span,
                            },
                        );
                        if compound {
                            op(ctx, HirOp::LoadLocal { id: obj_slot, span: e.span });
                        }
                        compile_expression(key_expr, ctx)?;
                        if compound {
                            op(ctx, HirOp::ToPropertyKey { span: e.span });
                        }
                        op(
                            ctx,
                            HirOp::StoreLocal {
                                id: key_slot,
                                span: e.span,
                            },
                        );
                        if compound {
                            op(ctx, HirOp::Pop { span: e.span });
                        }
                        if compound {
                            ctx.target = Some(AssignTarget::At { object: obj_slot, key: key_slot });
                        }
                        compile_expression(&e.right, ctx)?;
                        let value_slot = alloc_slot(ctx);
                        op(
                            ctx,
                            HirOp::StoreLocal {
                                id: value_slot,
                                span: e.span,
                            },
                        );
                        op(
                            ctx,
                            HirOp::LoadLocal {
                                id: obj_slot,
                                span: e.span,
                            },
                        );
                        op(
                            ctx,
                            HirOp::LoadLocal {
                                id: key_slot,
                                span: e.span,
                            },
                        );
                        op(
                            ctx,
                            HirOp::LoadLocal {
                                id: value_slot,
                                span: e.span,
                            },
                        );
                        ctx.blocks[ctx.current_block]
                            .ops
                            .push(HirOp::SetPropDyn { span: e.span });
                    }
                }
            }
            Expression::ObjectLiteral(_) | Expression::ArrayLiteral(_) => {
                if let Some(binding) = expr_to_binding_for_assign(e.left.as_ref()) {
                    compile_expression(&e.right, ctx)?;
                    let src_slot = ctx.next_slot;
                    ctx.next_slot += 1;
                    ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal {
                        id: src_slot,
                        span: e.span,
                    });
                    compile_binding_from_slot(
                        &binding,
                        src_slot,
                        BindingStoreMode::AssignExisting,
                        "assignment to undefined variable '{}'",
                        e.span,
                        ctx,
                    )?;
                    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
                        id: src_slot,
                        span: e.span,
                    });
                } else {
                    return Err(LowerError::Unsupported(
                        format!("assignment to unsupported target ({})", format!("{:?}", e.left).split(|c: char| !c.is_alphanumeric()).next().unwrap_or("?")),
                        Some(e.span),
                    ));
                }
            }
            Expression::Call(_) => {
                // Web-compatible sloppy code: the call runs, then the assignment throws.
                compile_expression(&e.left, ctx)?;
                op(ctx, HirOp::Pop { span: e.span });
                op(ctx, HirOp::LoadConst { value: HirConst::String("Invalid left-hand side in assignment".to_string()), span: e.span });
                op(ctx, HirOp::CallBuiltin { builtin: b("Error", "ReferenceError"), argc: 1, span: e.span });
                set_term(ctx, HirTerminator::Throw { span: e.span });
                let rest = new_block(ctx, e.span);
                ctx.current_block = rest as usize;
                op(ctx, HirOp::LoadConst { value: HirConst::Undefined, span: e.span });
            }
            _ => {
                return Err(LowerError::Unsupported(
                    format!("assignment to unsupported target ({})", format!("{:?}", e.left).split(|c: char| !c.is_alphanumeric()).next().unwrap_or("?")),
                    Some(e.span),
                ));
            }
        },
        Expression::LogicalAssign(e) => {
            compile_logical_assign(e, ctx)?;
        }
        Expression::Target(e) => match ctx.target.take() {
            Some(target) => load_target(&target, e.span, ctx),
            None => return Err(LowerError::Unsupported("a target outside its assignment".to_string(), Some(e.span))),
        },
        Expression::Call(e) if names::names_by_key(e) => names::compile_named_by_key(e, ctx)?,
        Expression::Call(e) if class::is_marker(e) => class::compile_marker(e, ctx)?,
        Expression::Call(e) if e.optional => compile_optional_call(e, chain_end, ctx)?,
        Expression::Call(e) => match e.callee.as_ref() {
            Expression::Member(m) if matches!(m.object.as_ref(), Expression::Super(_)) => {
                // super.method(args) → SuperClass.prototype.method called with this as receiver
                // CallMethod stack: [this_receiver, method_fn, ...args] → result
                let super_span = m.object.span();
                emit_this(ctx, e.span)?;
                emit_super_base(ctx, super_span);
                match &m.property {
                    MemberProperty::Identifier(name) => op(ctx, HirOp::GetProp { key: name.clone(), span: e.span }),
                    MemberProperty::Expression(key_expr) => {
                        compile_expression(key_expr, ctx)?;
                        op(ctx, HirOp::GetPropDyn { span: e.span });
                    }
                }
                if args_has_spread(&e.args) {
                    // [this, method] are on the stack: `Reflect.apply(method, this, [...args])`.
                    op(ctx, HirOp::Swap { span: e.span });
                    compile_spread_list(call_arg_items(&e.args), ctx, e.span)?;
                    op(ctx, HirOp::CallBuiltin { builtin: b("Reflect", "apply"), argc: 3, span: e.span });
                    return Ok(());
                }
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                op(
                    ctx,
                    HirOp::CallMethod {
                        argc: e.args.len() as u32,
                        span: e.span,
                    },
                );
            }
            Expression::Member(m) => {
                if let MemberProperty::Expression(key_expr) = &m.property {
                    if args_has_spread(&e.args) {
                        compile_member_call_with_spread(m, &e.args, chain_end, ctx, e.span)?;
                    } else {
                        compile_chain_object(&m.object, m.optional, chain_end, ctx)?;
                        ctx.blocks[ctx.current_block]
                            .ops
                            .push(HirOp::Dup { span: e.span });
                        compile_expression(key_expr, ctx)?;
                        ctx.blocks[ctx.current_block]
                            .ops
                            .push(HirOp::GetPropDyn { span: e.span });
                        for arg in &e.args {
                            compile_call_arg(arg, ctx, e.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallMethod {
                            argc: e.args.len() as u32,
                            span: e.span,
                        });
                    }
                } else {
                    let MemberProperty::Identifier(prop) = &m.property else { unreachable!("the other kind is above") };
                    if args_has_spread(&e.args) {
                        compile_member_call_with_spread(m, &e.args, chain_end, ctx, e.span)?;
                    } else {
                        compile_chain_object(&m.object, m.optional, chain_end, ctx)?;
                        ctx.blocks[ctx.current_block]
                            .ops
                            .push(HirOp::Dup { span: e.span });
                        if class::is_private(prop) {
                            class::read(prop, e.span, ctx)?;
                        } else {
                            ctx.blocks[ctx.current_block].ops.push(HirOp::GetProp {
                                key: prop.to_string(),
                                span: e.span,
                            });
                        }
                        for arg in &e.args {
                            compile_call_arg(arg, ctx, e.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallMethod {
                            argc: e.args.len() as u32,
                            span: e.span,
                        });
                    }
                }
            }
            Expression::FunctionExpr(fe) => {
                if args_has_spread(&e.args) {
                    compile_call_with_spread(e.callee.as_ref(), None, &e.args, chain_end, ctx, e.span)?;
                } else {
                    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
                        value: HirConst::Undefined,
                        span: e.span,
                    });
                    compile_function_expr(fe, ctx)?;
                    for arg in &e.args {
                        compile_call_arg(arg, ctx, e.span)?;
                    }
                    ctx.blocks[ctx.current_block].ops.push(HirOp::CallMethod {
                        argc: e.args.len() as u32,
                        span: e.span,
                    });
                }
            }
            Expression::ArrowFunction(af) => {
                if args_has_spread(&e.args) {
                    compile_call_with_spread(e.callee.as_ref(), None, &e.args, chain_end, ctx, e.span)?;
                } else {
                    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
                        value: HirConst::Undefined,
                        span: e.span,
                    });
                    compile_arrow_inline(af, ctx)?;
                    for arg in &e.args {
                        compile_call_arg(arg, ctx, e.span)?;
                    }
                    ctx.blocks[ctx.current_block].ops.push(HirOp::CallMethod {
                        argc: e.args.len() as u32,
                        span: e.span,
                    });
                }
            }
            Expression::Identifier(id)
                if with_applies(&id.name, ctx)
                    && !args_has_spread(&e.args)
                    && !(matches!(id.name.as_str(), "eval" | "__liora_template") && (0..ctx.with_object_slots.len()).all(|index| is_env_binding(ctx, index)) && means_builtin_ignoring_env(&id.name, ctx)) =>
            {
                compile_identifier_call_with(e, id, ctx)?;
            }
            Expression::Identifier(id) if args_has_spread(&e.args) && means_builtin(id, "eval", ctx) => {
                let elements = e.args.iter().map(|arg| match arg {
                    CallArg::Expr(expression) => ArrayElement::Expr(expression.clone()),
                    CallArg::Spread(expression) => ArrayElement::Spread(expression.clone()),
                }).collect();
                compile_expression(&Expression::ArrayLiteral(ArrayLiteralExpr { id: e.id, span: e.span, elements }), ctx)?;
                op(ctx, HirOp::LoadConst { value: HirConst::Int(0), span: e.span });
                op(ctx, HirOp::GetPropDyn { span: e.span });
                emit_eval_scope(ctx, e.span);
                op(ctx, HirOp::CallBuiltin { builtin: b("Global", "eval"), argc: 1, span: e.span });
            }
            Expression::Identifier(_) if args_has_spread(&e.args) => {
                compile_call_with_spread(e.callee.as_ref(), None, &e.args, chain_end, ctx, e.span)?;
            }
            Expression::Identifier(id) if means_builtin(id, "eval", ctx) => {
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                emit_eval_scope(ctx, e.span);
                ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                    builtin: b("Global", "eval"),
                    argc: e.args.len() as u32,
                    span: e.span,
                });
            }
            Expression::Identifier(id) if id.name.starts_with(USING_HELPER) => {
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                    builtin: b("Using", &id.name[USING_HELPER.len()..]),
                    argc: e.args.len() as u32,
                    span: e.span,
                });
            }
            Expression::Identifier(id) if means_builtin(id, "__liora_template", ctx) => {
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                    builtin: b("Global", "__liora_template"),
                    argc: e.args.len() as u32,
                    span: e.span,
                });
            }
            Expression::Identifier(id) => {
                // A direct call carries the function index in one byte.
                let direct = (!is_bound(&id.name, ctx) && !ctx.allow_function_captures).then(|| func_index.get(&id.name).copied()).flatten();
                if let Some(func_index) = direct.filter(|index| *index <= u32::from(u8::MAX)) {
                    for arg in &e.args {
                        compile_call_arg(arg, ctx, e.span)?;
                    }
                    op(ctx, HirOp::Call { func_index, argc: e.args.len() as u32, span: e.span });
                    return Ok(());
                }
                let known = ctx.allow_function_captures || is_bound(&id.name, ctx) || func_index.contains_key(&id.name);
                op(ctx, HirOp::LoadConst { value: HirConst::Undefined, span: e.span });
                if known {
                    compile_expression(&e.callee, ctx)?;
                } else {
                    op(ctx, HirOp::LoadConst { value: HirConst::Global(id.name.clone()), span: id.span });
                }
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                op(ctx, HirOp::CallMethod { argc: e.args.len() as u32, span: e.span });
            }
            Expression::Super(s) => {
                // super(...args) in a constructor: calls SuperClass.call(this, ...args)
                compile_super_call(&e.args, s.span, ctx)?;
            }
            _ => {
                if args_has_spread(&e.args) {
                    compile_call_with_spread(e.callee.as_ref(), None, &e.args, chain_end, ctx, e.span)?;
                } else {
                    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
                        value: HirConst::Undefined,
                        span: e.span,
                    });
                    compile_chain_object(e.callee.as_ref(), false, chain_end, ctx)?;
                    for arg in &e.args {
                        compile_call_arg(arg, ctx, e.span)?;
                    }
                    ctx.blocks[ctx.current_block].ops.push(HirOp::CallMethod {
                        argc: e.args.len() as u32,
                        span: e.span,
                    });
                }
            }
        },
        Expression::New(n) => {
            if args_has_spread(&n.args) {
                compile_new_with_spread(n.callee.as_ref(), &n.args, ctx, n.span)?;
            } else {
                let direct = match n.callee.as_ref() {
                    Expression::Identifier(id) if !ctx.allow_function_captures && !is_bound(&id.name, ctx) => {
                        get_func_index(ctx).get(&id.name).or_else(|| ctx.func_index.get(&id.name)).copied()
                    }
                    _ => None,
                };
                let direct = direct.filter(|index| *index <= u32::from(u8::MAX));
                if direct.is_none() {
                    compile_expression(&n.callee, ctx)?;
                }
                for arg in &n.args {
                    compile_call_arg(arg, ctx, n.span)?;
                }
                let argc = n.args.len() as u32;
                op(ctx, match direct {
                    Some(func_index) => HirOp::New { func_index, argc, span: n.span },
                    None => HirOp::NewMethod { argc, span: n.span },
                });
            }
        }
        Expression::ObjectLiteral(e) => {
            let mut plain = 0;
            let proto_prop = e.properties.iter().find_map(|property| {
                let ObjectPropertyOrSpread::Property(p) = property else {
                    return None;
                };
                match &p.key {
                    ObjectPropertyKey::Static(key)
                        if key == "__proto__" && p.kind == ObjectPropertyKind::Data && !matches!(&p.value, Expression::FunctionExpr(f) if f.is_method) =>
                    {
                        Some(&p.value)
                    }
                    _ => None,
                }
            });
            if let Some(proto_expr) = proto_prop {
                compile_expression(proto_expr, ctx)?;
                ctx.blocks[ctx.current_block]
                    .ops
                    .push(HirOp::NewObjectWithProto { span: e.span });
            } else {
                plain = plain_members(e);
                if plain == 0 {
                    op(ctx, HirOp::NewObject { span: e.span });
                }
            }
            if plain > 0 {
                // Their values wait on the stack: nothing sees the object before it has them.
                let mut keys = Vec::with_capacity(plain);
                for property in &e.properties[..plain] {
                    if let ObjectPropertyOrSpread::Property(property) = property
                        && let ObjectPropertyKey::Static(key) = &property.key
                    {
                        compile_expression(&property.value, ctx)?;
                        keys.push(key.clone());
                    }
                }
                op(ctx, HirOp::ObjectOf { keys: keys.into(), span: e.span });
            }
            let outer_super_name = ctx.super_name.clone();
            let has_home = e.properties.iter().any(uses_super);
            if has_home {
                let slot = alloc_slot(ctx);
                renew_bindings(&[slot], e.span, ctx);
                op(ctx, HirOp::Dup { span: e.span });
                op(ctx, HirOp::StoreLocal { id: slot, span: e.span });
                ctx.super_name = home_object_name(e.id);
                ctx.locals.push_scope();
                let name = ctx.super_name.clone();
                if ctx.allow_function_captures {
                    ctx.locals.bind_scoped(&name, slot);
                } else {
                    ctx.locals.bind_plain(&name, slot);
                }
            }
            // Static keys defined as accessors so far: a later data
            // property of that name replaces the accessor.
            let mut accessor_keys: Vec<&str> = Vec::new();
            for property in &e.properties[plain..] {
                match property {
                    ObjectPropertyOrSpread::Spread(expr) => {
                        ctx.blocks[ctx.current_block]
                            .ops
                            .push(HirOp::Dup { span: e.span });
                        compile_expression(expr, ctx)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Object", "copyData"),
                            argc: 2,
                            span: e.span,
                        });
                        ctx.blocks[ctx.current_block]
                            .ops
                            .push(HirOp::Pop { span: e.span });
                    }
                    ObjectPropertyOrSpread::Property(property)
                        if property.kind != ObjectPropertyKind::Data =>
                    {
                        if let ObjectPropertyKey::Static(key) = &property.key {
                            accessor_keys.push(key);
                        }
                        compile_literal_accessor(property, ctx, e.span)?;
                    }
                    ObjectPropertyOrSpread::Property(property) => match &property.key {
                        ObjectPropertyKey::Static(key) => {
                            let method = matches!(&property.value, Expression::FunctionExpr(f) if f.is_method);
                            if key == "__proto__" && !method {
                                continue;
                            }
                            if accessor_keys.contains(&key.as_str()) {
                                let ops = &mut ctx.blocks[ctx.current_block].ops;
                                ops.push(HirOp::Dup { span: e.span });
                                ops.push(HirOp::LoadConst { value: HirConst::String(key.clone()), span: e.span });
                                ops.push(HirOp::Delete { span: e.span });
                                ops.push(HirOp::Pop { span: e.span });
                            }
                            ctx.blocks[ctx.current_block]
                                .ops
                                .push(HirOp::Dup { span: e.span });
                            compile_expression(&property.value, ctx)?;
                            ctx.blocks[ctx.current_block]
                                .ops
                                .push(HirOp::Swap { span: e.span });
                            op(ctx, HirOp::DefineNext { span: e.span });
                            ctx.blocks[ctx.current_block].ops.push(HirOp::SetProp {
                                key: key.clone(),
                                span: e.span,
                            });
                            ctx.blocks[ctx.current_block]
                                .ops
                                .push(HirOp::Pop { span: e.span });
                        }
                        ObjectPropertyKey::Computed(key_expr) => {
                            ctx.blocks[ctx.current_block]
                                .ops
                                .push(HirOp::Dup { span: e.span });
                            compile_expression(key_expr, ctx)?;
                            op(ctx, HirOp::ToPropertyKey { span: e.span });
                            compile_expression(&property.value, ctx)?;
                            if names::is_anonymous_function(&property.value) {
                                names::name_function("", e.span, ctx);
                            }
                            op(ctx, HirOp::DefineNext { span: e.span });
                            ctx.blocks[ctx.current_block]
                                .ops
                                .push(HirOp::SetPropDyn { span: e.span });
                            ctx.blocks[ctx.current_block]
                                .ops
                                .push(HirOp::Pop { span: e.span });
                        }
                    },
                }
            }
            if has_home {
                ctx.locals.pop_scope();
                ctx.super_name = outer_super_name;
            }
        }
        Expression::ArrayLiteral(e) => {
            // Most arrays are built by adding to the end; only holes need indices.
            let has_holes = e.elements.iter().any(|x| matches!(x, ArrayElement::Hole));
            let has_spread = !has_holes || e.elements.iter().any(|x| matches!(x, ArrayElement::Spread(_)));
            let plain: Vec<&Expression> = e.elements.iter().map_while(|x| if let ArrayElement::Expr(expr) = x { Some(expr) } else { None }).collect();
            if plain.len() == e.elements.len() && !plain.is_empty() {
                // The first ones wait on the stack, so the array starts with them.
                let (first, rest) = plain.split_at(plain.len().min(MOST_WAITING));
                first.iter().try_for_each(|expr| compile_expression(expr, ctx))?;
                op(ctx, HirOp::ArrayOf { taken: first.len() as u8, total: plain.len().min(usize::from(u16::MAX)) as u16, span: e.span });
                for expr in rest {
                    compile_expression(expr, ctx)?;
                    op(ctx, HirOp::Append { span: e.span });
                }
            } else if has_spread {
                let items = e.elements.iter().map(|elem| match elem {
                    ArrayElement::Expr(expr) => Some((false, expr)),
                    ArrayElement::Spread(expr) => Some((true, expr)),
                    ArrayElement::Hole => None,
                });
                compile_spread_list(items, ctx, e.span)?;
            } else {
                ctx.blocks[ctx.current_block]
                    .ops
                    .push(HirOp::NewArray { span: e.span });
                for (i, elem) in e.elements.iter().enumerate() {
                    ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::Dup { span: e.span });
                    match elem {
                        ArrayElement::Expr(expr) => compile_expression(expr, ctx)?,
                        ArrayElement::Spread(_) => {}
                        // An elision leaves a hole: nothing is stored at its index.
                        ArrayElement::Hole => {
                            ctx.blocks[ctx.current_block].ops.push(HirOp::Pop { span: e.span });
                            continue;
                        }
                    }
                    ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::Swap { span: e.span });
                    ctx.blocks[ctx.current_block].ops.push(HirOp::SetProp {
                        key: i.to_string(),
                        span: e.span,
                    });
                    ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::Pop { span: e.span });
                }
                // A trailing elision still counts toward the length.
                if matches!(e.elements.last(), Some(ArrayElement::Hole)) {
                    let length = e.elements.len() as i32;
                    let ops = &mut ctx.blocks[ctx.current_block].ops;
                    ops.push(HirOp::Dup { span: e.span });
                    ops.push(HirOp::LoadConst { value: HirConst::Int(length as i64), span: e.span });
                    ops.push(HirOp::Swap { span: e.span });
                    ops.push(HirOp::SetProp { key: "length".to_string(), span: e.span });
                    ops.push(HirOp::Pop { span: e.span });
                }
            }
        }
        Expression::Member(e)
            if matches!(e.object.as_ref(), Expression::Super(_)) && !e.optional =>
        {
            guard_super_this(&e.property, ctx, e.span)?;
            emit_super_base(ctx, e.object.span());
            emit_member_key(&e.property, ctx, e.span)?;
            emit_this(ctx, e.span)?;
            op(ctx, HirOp::CallBuiltin { builtin: b("Reflect", "get"), argc: 3, span: e.span });
        }
        Expression::Member(e) if scalar_slot(e, ctx).is_some() => {
            let slot = scalar_slot(e, ctx).unwrap_or_default();
            op(ctx, HirOp::LoadLocal { id: slot, span: e.span });
        }
        Expression::Member(e) => {
            compile_chain_object(&e.object, e.optional, chain_end, ctx)?;
            match &e.property {
                MemberProperty::Identifier(key) if class::is_private(key) => {
                    class::read(key, e.span, ctx)?;
                }
                MemberProperty::Identifier(key) => {
                    ctx.blocks[ctx.current_block].ops.push(HirOp::GetProp {
                        key: key.clone(),
                        span: e.span,
                    });
                }
                MemberProperty::Expression(key_expr) => {
                    compile_expression(key_expr, ctx)?;
                    ctx.blocks[ctx.current_block]
                        .ops
                        .push(HirOp::GetPropDyn { span: e.span });
                }
            }
        }
        Expression::FunctionExpr(fe) => {
            compile_function_expr(fe, ctx)?;
        }
        Expression::ArrowFunction(af) => {
            compile_arrow_inline(af, ctx)?;
        }
        Expression::ClassExpr(ce) => {
            compile_class_expr(&ce.clone(), ctx)?;
        }
        Expression::Super(s) => {
            emit_super_constructor(ctx, s.span);
        }
        Expression::NewTarget(new_target) => {
            // An arrow reads its enclosing function's `new.target` (bound as
            // `%newtarget` when that function has arrows); elsewhere it is the frame's.
            if (ctx.is_arrow || ctx.eval_wrapper || ctx.in_field_value) && (ctx.locals.contains_key(NEW_TARGET_NAME) || ctx.outer_binding_names.contains(NEW_TARGET_NAME)) {
                let name = IdentifierExpr { id: new_target.id, span: new_target.span, name: NEW_TARGET_NAME.to_string() };
                compile_identifier_default(&name, ctx)?;
            } else if ctx.is_arrow {
                ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst { value: HirConst::Undefined, span: new_target.span });
            } else {
                ctx.blocks[ctx.current_block].ops.push(HirOp::LoadNewTarget { span: new_target.span });
            }
        }
        Expression::Yield(y) => {
            if let Some(arg) = &y.argument {
                compile_expression(arg, ctx)?;
            } else {
                ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
                    value: HirConst::Undefined,
                    span: y.span,
                });
            }
            if y.delegate {
                compile_yield_delegate(y.span, ctx);
            } else {
                if ctx.async_generator {
                    ctx.blocks[ctx.current_block].ops.push(HirOp::Await { span: y.span });
                }
                ctx.blocks[ctx.current_block]
                    .ops
                    .push(HirOp::Yield { span: y.span });
                compile_resume_return_check(y.span, ctx);
            }
        }
        Expression::Await(a) => {
            compile_expression(&a.argument, ctx)?;
            ctx.blocks[ctx.current_block]
                .ops
                .push(HirOp::Await { span: a.span });
        }
    }
    Ok(())
}

#[path = "delegate.rs"]
mod delegate;
use delegate::compile_yield_delegate;
#[path = "names.rs"]
mod names;
#[path = "class.rs"]
mod class;
#[path = "derived.rs"]
mod derived;

#[cfg(test)]
mod tests {
    fn printed(script: &str) -> Vec<String> {
        crate::realm::printed_by(script)
    }

    #[test]
    fn computed_class_keys_run_once_in_order() {
        let out = printed(
            "var log = []; function k(n) { log.push(n); return n; } class A { [k('a')]() {} static [k('b')] = k('c'); [k('d')] = 1; } new A(); new A(); print(log.join());",
        );
        assert_eq!(out, ["a,b,d,c"]);
    }

    #[test]
    fn private_names_are_checked_on_access() {
        let out = printed(
            "class P { #x = 1; static read(o) { try { return o.#x; } catch (e) { return e instanceof TypeError; } } } print(P.read(new P()), P.read({}));",
        );
        assert_eq!(out, ["1 true"]);
    }

    #[test]
    fn array_patterns_close_their_iterator() {
        let out = printed(
            "var closed = 0; var it = { [Symbol.iterator]() { return { next() { return { done: false, value: 1 }; }, return() { closed++; return {}; } }; } }; var [a] = it; print(closed);",
        );
        assert_eq!(out, ["1"]);
    }

    #[test]
    fn classes_check_their_heritage_and_derived_returns() {
        let out = printed(
            "class D extends class {} { constructor() { super(); return 1; } } try { new D(); } catch (e) { print(e instanceof TypeError); } try { class E extends (() => {}) {} } catch (e) { print(e instanceof TypeError); }",
        );
        assert_eq!(out, ["true", "true"]);
    }

    #[test]
    fn super_call_reads_prototype_of_constructor_and_requires_constructor() {
        let out = printed(
            "class A { constructor() { this.k = 'A'; } } class B { constructor() { this.k = 'B'; } } class C extends A { constructor() { super(); } } Object.setPrototypeOf(C, B); print(new C().k); var seen = false, caught; class D extends A { constructor() { try { super(seen = true); } catch (e) { caught = e; } } } Object.setPrototypeOf(D, parseInt); try { new D(); } catch (e) {} print(seen, caught instanceof TypeError);",
        );
        assert_eq!(out, ["B", "true true"]);
    }

    #[test]
    fn derived_return_is_checked_after_try_blocks_leave() {
        let out = printed(
            "class B {} var c = 0; class D extends B { constructor() { try { return 1; } catch (e) { c++; } } } try { new D(); } catch (e) { print(e instanceof TypeError, c); } class E extends B { constructor() { try { return; } catch (e) { c++; } } } try { new E(); } catch (e) { print(e instanceof ReferenceError, c); }",
        );
        assert_eq!(out, ["true 0", "true 0"]);
    }

    #[test]
    fn super_key_reads_this_first_and_strict_store_may_fail() {
        let out = printed(
            "class B { constructor() { throw 1; } } class D extends B { constructor() { super[super()] = 0; } } try { new D(); } catch (e) { print(e instanceof ReferenceError); } var o = { m() { 'use strict'; Object.freeze(o); try { super.y = 1; } catch (e) { return e instanceof TypeError; } } }; print(o.m());",
        );
        assert_eq!(out, ["true", "true"]);
    }

    #[test]
    fn storing_to_null_or_undefined_throws_after_the_value_is_evaluated() {
        let out = printed(
            "var n = 0, b = null, u; try { b.x = n += 1; } catch (e) { print(e instanceof TypeError, n); } try { u['k'] = n += 1; } catch (e) { print(e instanceof TypeError, n); }",
        );
        assert_eq!(out, ["true 1", "true 2"]);
    }

    #[test]
    fn destructuring_evaluates_member_target_before_reading_source() {
        let out = printed(
            "var l = []; var src = { get a() { l.push('get'); return 1; } }; var t = { set x(v) { l.push('set'); } }; ({ a: (l.push('target'), t).x } = src); ({ [(l.push('key'), 'a')]: (l.push('t2'), t)[(l.push('k2'), 'x')] } = src); print(l.join());",
        );
        assert_eq!(out, ["target,get,set,key,t2,k2,get,set"]);
    }

    #[test]
    fn super_key_is_evaluated_before_assigned_value() {
        let out = printed(
            "var l = []; class C extends class {} { m() { super[(l.push('k'), 'a')] = (l.push('v'), 1); } } new C().m(); print(l.join());",
        );
        assert_eq!(out, ["k,v"]);
    }

    #[test]
    fn parenthesized_target_does_not_name_function() {
        let out = printed("var f, g; (f) = function () {}; g = function () {}; print(f.name === '', g.name);");
        assert_eq!(out, ["true g"]);
    }

    #[test]
    fn call_as_for_head_target_throws_reference_error_in_sloppy_code() {
        let out = printed(
            "var n = 0; function f() { n++; return {}; } try { for (f() in [1]) {} } catch (e) { print(e instanceof ReferenceError, n); } try { for (f() of [1]) {} } catch (e) { print(e instanceof ReferenceError, n); }",
        );
        assert_eq!(out, ["true 1", "true 2"]);
    }

    #[test]
    fn continue_reaches_loop_through_any_label_of_its_set() {
        let out = printed(
            "var c = 0; a: b: for (var i = 0; i < 3; i++) { c++; continue a; } var d = 0; x: y: z: while (d < 3) { d++; continue x; } print(c, d);",
        );
        assert_eq!(out, ["3 3"]);
    }

    #[test]
    fn primitives_iterate_through_their_prototype() {
        let out = printed(
            "Boolean.prototype[Symbol.iterator] = function* () { yield this.valueOf(); }; function* g() { yield* true; } print([...true].join(), [...g()].join()); for (var x of false) print(x); var [a] = true; print(a);",
        );
        assert_eq!(out, ["true true", "false", "true"]);
    }

    #[test]
    fn function_keys_list_indices_then_standard_names_then_rest_with_symbols_apart() {
        let out = printed(
            "var s = Symbol('s'); class C { static method() {} static length() {} static 2() {} static 1() {} static [s]() {} static z() {} } print(Reflect.ownKeys(C).map(String).join(), Object.getOwnPropertySymbols(C).length);",
        );
        assert_eq!(out, ["1,2,length,name,prototype,method,z,Symbol(s) 1"]);
    }

    #[test]
    fn postfix_update_gives_back_the_old_number_exactly() {
        let out = printed(
            "var x = -0.1; var y = x++; var o = { p: -0.1, s: '5' }; var q = o.p--; var t = o.s++; var i = 0, a = [10]; var r = a[i++]++; print(y, x, q, o.p, t, o.s, r, a[0], i);",
        );
        assert_eq!(out, ["-0.1 0.9 -0.1 -1.1 5 6 10 11 1"]);
    }

    #[test]
    fn literals_and_fields_define_over_read_only_inherited_properties() {
        let out = printed(
            "Object.defineProperty(Object.prototype, 'prop', { value: 100, writable: false, configurable: true }); var o = { prop: 12 }; var k = 'prop'; var p = { [k]: 1 }; class C { prop = 3; } print(o.prop, p.prop, new C().prop, Object.prototype.hasOwnProperty.call(o, 'prop'));",
        );
        assert_eq!(out, ["12 1 3 true"]);
    }

    #[test]
    fn new_takes_tagged_template_and_shorthand_proto_defines() {
        let out = printed(
            "var arg = null; function K(x) { arg = x; } var tag = function (x) { return K; }; var i = new tag`a`; var j = new tag`b`('c'); var __proto__ = 2; var o = { __proto__, }; print(i instanceof K, arg, Object.prototype.hasOwnProperty.call(o, '__proto__'), o.__proto__);",
        );
        assert_eq!(out, ["true c true 2"]);
    }

    #[test]
    fn async_before_function_on_next_line_is_a_name() {
        let out = printed("try { (function () { async\nfunction foo() {} })(); print('no'); } catch (e) { print(e instanceof ReferenceError); }");
        assert_eq!(out, ["true"]);
    }

    #[test]
    fn parameter_closures_do_not_see_body_variables() {
        let out = printed(
            "var x = 'outer', probe; (function (a = probe = function () { return x; }) { var x = 'inner'; })(); print(probe());",
        );
        assert_eq!(out, ["outer"]);
    }

    #[test]
    fn updates_keep_a_bigint_a_bigint_on_any_target() {
        let out = crate::realm::printed_by(
            "var g = 1n; g++; var o = { x: 5n }; o.x++; --o.x; var a = [1n]; a[0]++; var f = function () { g--; }; f(); print(g, o.x, a[0], o.x++, o.x);",
        );
        assert_eq!(out, ["1n 5n 2n 5n 6n"]);
    }

    use super::*;
    use crate::frontend::Parser;
    use crate::ir::hir_to_bytecode;
    use crate::vm::interpret;

    #[test]
    fn lower_this() {
        let result =
            crate::driver::Driver::run("function main() { return typeof this; }").expect("run");
        assert_eq!(
            result, 0,
            "typeof undefined is 'undefined' string, to_i64=0"
        );
    }

    #[test]
    fn lower_simple_return() {
        let mut parser = Parser::new("function main() { return 42; }");
        let script = parser.parse().expect("parse");
        let funcs = script_to_hir(&script).expect("lower");
        assert_eq!(funcs.len(), 1);
        assert_eq!(funcs[0].name.as_deref(), Some("main"));
        assert_eq!(funcs[0].blocks[0].ops.len(), 1);
    }

    #[test]
    fn lower_add_literals() {
        let mut parser = Parser::new("function main() { return 1+2; }");
        let script = parser.parse().expect("parse");
        let funcs = script_to_hir(&script).expect("lower");
        let ops = &funcs[0].blocks[0].ops;
        assert_eq!(ops.len(), 3, "expected 3 ops, got {:?}", ops);
        let cf = hir_to_bytecode(&funcs[0]);
        let completion = interpret(&cf.chunk).expect("interpret");
        if let crate::vm::Completion::Return(v) = completion {
            assert_eq!(v.to_i64(), 3);
        } else {
            panic!("expected Return");
        }
    }

    #[test]
    fn lower_reduce_arrow_expression_body() {
        let result =
            crate::driver::Driver::run("function main(){ return [1,2,3].reduce((a,x)=>a+x, 0); }")
                .expect("run");
        assert_eq!(
            result, 6,
            "arrow expression body must not parse comma as part of body"
        );
    }

    #[test]
    fn lower_method_this_binding_custom_push() {
        let result = crate::driver::Driver::run(
            "function main(){ var s = { items: [] }; s.push = function(val){ return this.items.push(val); }; return s.push(1); }",
        )
        .expect("run");
        assert_eq!(
            result, 1,
            "s.push(1) must call custom function with this=s, which pushes to this.items and returns length"
        );
    }

    #[test]
    fn lower_assign_computed_prop_rhs_reads_same_prop() {
        let result = crate::driver::Driver::run(
            "function main(){ var acc = {}; acc[6] = (acc[6] || []).concat(6.1); acc[6] = (acc[6] || []).concat(6.3); return acc[6].length; }",
        )
        .expect("run");
        assert_eq!(
            result, 2,
            "acc[key]=expr where expr reads acc[key] must use saved obj/key for SetPropDyn"
        );
    }

    #[test]
    fn lower_locals_and_add() {
        let mut parser = Parser::new("function main() { let x = 1; let y = 2; return x + y; }");
        let script = parser.parse().expect("parse");
        let funcs = script_to_hir(&script).expect("lower");
        assert_eq!(funcs.len(), 1);
        assert_eq!(funcs[0].num_locals, 2, "x and y; no arguments slot without an `arguments` reference");
        let cf = hir_to_bytecode(&funcs[0]);
        let completion = interpret(&cf.chunk).expect("interpret");
        if let crate::vm::Completion::Return(v) = completion {
            assert_eq!(v.to_i64(), 3, "got {:?}", v);
        } else {
            panic!("expected Return, got {:?}", completion);
        }
    }

    #[test]
    fn lower_if_then() {
        let mut parser = Parser::new("function main() { if (1) return 1; return 0; }");
        let script = parser.parse().expect("parse");
        let funcs = script_to_hir(&script).expect("lower");
        let cf = hir_to_bytecode(&funcs[0]);
        let completion = interpret(&cf.chunk).expect("interpret");
        if let crate::vm::Completion::Return(v) = completion {
            assert_eq!(v.to_i64(), 1);
        } else {
            panic!("expected Return(1)");
        }
    }

    #[test]
    fn lower_if_else() {
        let mut parser = Parser::new("function main() { if (0) return 1; else return 2; }");
        let script = parser.parse().expect("parse");
        let funcs = script_to_hir(&script).expect("lower");
        let cf = hir_to_bytecode(&funcs[0]);
        let completion = interpret(&cf.chunk).expect("interpret");
        if let crate::vm::Completion::Return(v) = completion {
            assert_eq!(v.to_i64(), 2);
        } else {
            panic!("expected Return(2)");
        }
    }

    #[test]
    fn lower_while() {
        let mut parser =
            Parser::new("function main() { let n = 0; while (n < 3) { n = n + 1; } return n; }");
        let script = parser.parse().expect("parse");
        let funcs = script_to_hir(&script).expect("lower");
        let cf = hir_to_bytecode(&funcs[0]);
        let completion = interpret(&cf.chunk).expect("interpret");
        if let crate::vm::Completion::Return(v) = completion {
            assert_eq!(v.to_i64(), 3);
        } else {
            panic!("expected Return(3)");
        }
    }

    #[test]
    fn lower_while_simple() {
        let mut parser = Parser::new("function main() { let n = 0; while (0) {} return n; }");
        let script = parser.parse().expect("parse");
        let funcs = script_to_hir(&script).expect("lower");
        let cf = hir_to_bytecode(&funcs[0]);
        let completion = interpret(&cf.chunk).expect("interpret");
        if let crate::vm::Completion::Return(v) = completion {
            assert_eq!(v.to_i64(), 0);
        } else {
            panic!("expected Return(0)");
        }
    }

    #[test]
    fn lower_call() {
        let mut parser =
            Parser::new("function add(a,b) { return a+b; } function main() { return add(1,2); }");
        let script = parser.parse().expect("parse");
        let funcs = script_to_hir(&script).expect("lower");
        let chunks: Vec<_> = funcs.iter().map(|f| hir_to_bytecode(f).chunk).collect();
        let global_funcs: Vec<(String, usize)> = funcs
            .iter()
            .enumerate()
            .filter_map(|(i, f)| {
                f.name
                    .as_ref()
                    .filter(|n| *n != "__init__")
                    .map(|n| (n.clone(), i))
            })
            .collect();
        let program = crate::vm::Program {
            chunks: std::rc::Rc::new(crate::vm::ChunkTable::from(chunks.clone())),
            entry: funcs
                .iter()
                .position(|f| f.name.as_deref() == Some("main"))
                .expect("main"),
            init_entry: None,
            global_funcs,
            nested: None,
        };
        let completion = crate::vm::interpret_program(&program).expect("interpret");
        if let crate::vm::Completion::Return(v) = completion {
            assert_eq!(v.to_i64(), 3);
        } else {
            panic!("expected Return(3), got {:?}", completion);
        }
    }

    #[test]
    fn lower_array_at() {
        let result =
            crate::driver::Driver::run("function main() { let a = [10, 20, 30]; return a.at(1); }")
                .expect("run");
        assert_eq!(result, 20, "Array.prototype.at(1)");
    }

    #[test]
    fn lower_string_at() {
        let result = crate::driver::Driver::run(
            "function main() { let s = \"hello\"; return s.at(1).charCodeAt(0); }",
        )
        .expect("run");
        assert_eq!(result, 101, "String.prototype.at(1) is 'e' (101)");
    }

    #[test]
    fn lower_call_with_spread() {
        let result =
            crate::driver::Driver::run("function main() { return Math.max(...[1, 2, 3]); }")
                .expect("run");
        assert_eq!(result, 3, "Math.max(...[1,2,3]) => 3");
        let result2 =
            crate::driver::Driver::run("function main() { return Math.max(0, ...[1, 2, 3]); }")
                .expect("run");
        assert_eq!(result2, 3, "Math.max(0, ...[1,2,3]) => 3");
    }

    #[test]
    fn lower_call_global_function() {
        let mut parser = Parser::new("function main() { return parseInt(\"10\"); }");
        let script = parser.parse().expect("parse");
        let funcs = script_to_hir(&script).expect("lower");
        let chunks: Vec<_> = funcs.iter().map(|f| hir_to_bytecode(f).chunk).collect();
        let program = crate::vm::Program {
            chunks: std::rc::Rc::new(crate::vm::ChunkTable::from(chunks)),
            entry: funcs
                .iter()
                .position(|f| f.name.as_deref() == Some("main"))
                .expect("main"),
            init_entry: None,
            global_funcs: Vec::new(),
            nested: None,
        };
        let completion = crate::vm::interpret_program(&program).expect("interpret");
        if let crate::vm::Completion::Return(v) = completion {
            assert_eq!(v.to_i64(), 10, "parseInt(\"10\") should be 10");
        } else {
            panic!("expected Return(10), got {:?}", completion);
        }
    }

    #[test]
    fn lower_for() {
        let mut parser = Parser::new(
            "function main() { let s = 0; for (let i = 0; i < 4; i = i + 1) { s = s + i; } return s; }",
        );
        let script = parser.parse().expect("parse");
        let funcs = script_to_hir(&script).expect("lower");
        let cf = hir_to_bytecode(&funcs[0]);
        let completion = interpret(&cf.chunk).expect("interpret");
        if let crate::vm::Completion::Return(v) = completion {
            assert_eq!(v.to_i64(), 6);
        } else {
            panic!("expected Return(6), got {:?}", completion);
        }
    }

    #[test]
    fn lower_object_literal() {
        let mut parser =
            Parser::new("function main() { let o = { x: 10, y: 20 }; return o.x + o.y; }");
        let script = parser.parse().expect("parse");
        let funcs = script_to_hir(&script).expect("lower");
        let cf = hir_to_bytecode(&funcs[0]);
        let completion = interpret(&cf.chunk).expect("interpret");
        if let crate::vm::Completion::Return(v) = completion {
            assert_eq!(v.to_i64(), 30);
        } else {
            panic!("expected Return(30), got {:?}", completion);
        }
    }

    #[test]
    fn lower_object_literal_proto() {
        let result = crate::driver::Driver::run(
            "function main() { let proto = { y: 10 }; let o = { __proto__: proto, x: 1 }; return o.x + o.y; }",
        )
        .expect("run");
        assert_eq!(result, 11, "__proto__ in object literal sets prototype");
    }

    #[test]
    fn lower_array_literal() {
        let mut parser = Parser::new("function main() { let a = [1, 2, 3]; return a.length; }");
        let script = parser.parse().expect("parse");
        let funcs = script_to_hir(&script).expect("lower");
        let cf = hir_to_bytecode(&funcs[0]);
        let completion = interpret(&cf.chunk).expect("interpret");
        if let crate::vm::Completion::Return(v) = completion {
            assert_eq!(v.to_i64(), 3);
        } else {
            panic!("expected Return(3), got {:?}", completion);
        }
    }

    #[test]
    fn lower_strict_eq_and_not() {
        let mut parser = Parser::new(
            "function main() { let a = 1; let b = 2; if (a === b) return 0; if (!(a < b)) return 0; return 1; }",
        );
        let script = parser.parse().expect("parse");
        let funcs = script_to_hir(&script).expect("lower");
        let cf = hir_to_bytecode(&funcs[0]);
        let completion = interpret(&cf.chunk).expect("interpret");
        if let crate::vm::Completion::Return(v) = completion {
            assert_eq!(v.to_i64(), 1, "1 !== 2 and 1 < 2, so should return 1");
        } else {
            panic!("expected Return(1), got {:?}", completion);
        }
    }

    #[test]
    fn lower_while_break_continue() {
        let mut parser = Parser::new(
            "function main() { let n = 0; while (n < 10) { n = n + 1; if (n < 5) continue; break; } return n; }",
        );
        let script = parser.parse().expect("parse");
        let funcs = script_to_hir(&script).expect("lower");
        let cf = hir_to_bytecode(&funcs[0]);
        let completion = interpret(&cf.chunk).expect("interpret");
        if let crate::vm::Completion::Return(v) = completion {
            assert_eq!(v.to_i64(), 5, "expected 5 when breaking after n reaches 5");
        } else {
            panic!("expected Return(5), got {:?}", completion);
        }
    }

    #[test]
    fn lower_switch() {
        let result = crate::driver::Driver::run(
            "function main() { switch (2) { case 1: return 1; case 2: return 2; default: return 0; } }",
        )
        .expect("run");
        assert_eq!(result, 2, "switch case 2");
    }

    #[test]
    fn unlabeled_break_in_loop_inside_switch_case_exits_the_loop() {
        let result = crate::driver::Driver::run(
            "function main() { let n = 0; switch (1) { case 1: for (let i = 0; i < 3; i++) { if (i === 1) break; n++; } n += 10; break; case 2: n = 99; } return n; }",
        )
        .expect("run");
        assert_eq!(result, 11, "break inside the loop must not leave the switch");
    }

    #[test]
    fn unlabeled_break_after_loop_inside_switch_case_exits_the_switch() {
        let result = crate::driver::Driver::run(
            "function main() { let n = 0; switch (1) { case 1: while (true) { break; } n = 5; break; case 2: n = 99; } return n; }",
        )
        .expect("run");
        assert_eq!(result, 5, "a switch break after a finished loop still exits the switch");
    }

    #[test]
    fn catch_pattern_defaults_do_not_see_the_block_bindings() {
        let result = crate::driver::Driver::run_to_string(
            "function main() { let x = 'outside'; let probe; try { throw []; } catch ([_ = probe = () => x]) { let x = 'inside'; } return probe(); }",
        )
        .expect("run");
        assert!(result.contains("outside"), "got {result}");
    }

    #[test]
    fn break_in_finally_without_value_completes_with_undefined() {
        let result = crate::driver::Driver::run_to_string(
            "function main() { return String(eval('99; do { try { 39 } finally { break; } } while (false);')) + ',' + eval('1; do { try { 39 } finally { 42; break; } } while (false);'); }",
        )
        .expect("run");
        assert_eq!(result, "undefined,42");
    }

    #[test]
    fn default_constructor_calls_the_current_prototype_of_the_class() {
        let result = crate::driver::Driver::run_to_string(
            "function main() { class A { constructor() { this.v = 1; } } class B { constructor() { this.v = 2; } } class D extends A {} Object.setPrototypeOf(D, B); return String(new D().v); }",
        )
        .expect("run");
        assert_eq!(result, "2");
    }

    #[test]
    fn class_named_by_assignment_does_not_bind_its_name_inside() {
        let result = crate::driver::Driver::run_to_string(
            "function main() { class A {} let c = class extends A {}; c = class extends c {}; return String(c.name) + (new c() instanceof A); }",
        )
        .expect("run");
        assert_eq!(result, "ctrue");
    }

    #[test]
    fn super_property_follows_the_current_prototype_of_the_home() {
        let result = crate::driver::Driver::run_to_string(
            "function main() { class A { m() { return 1; } static s() { return 1; } } class B extends A { m() { return super.m(); } static s() { return super.s(); } } let b = new B(); let before = [b.m(), B.s()]; Object.setPrototypeOf(B.prototype, { m() { return 2; } }); Object.setPrototypeOf(B, { s() { return 3; } }); return before.concat([b.m(), B.s()]).join(); }",
        )
        .expect("run");
        assert_eq!(result, "1,1,2,3");
    }

    #[test]
    fn for_of_reads_next_once_and_checks_each_result() {
        let result = crate::driver::Driver::run_to_string(
            "function main() { let loads = 0, count = 0; let iterator = {}; Object.defineProperty(iterator, 'next', { get() { loads++; return () => count++ < 3 ? { value: 1, done: false } : { done: true }; } }); for (const x of { [Symbol.iterator]() { return iterator; } }) {} let kind = 'none'; try { for (const x of { [Symbol.iterator]() { return { next() { return 1; } }; } }) {} } catch (e) { kind = e.constructor.name; } return loads + kind; }",
        )
        .expect("run");
        assert_eq!(result, "1TypeError");
    }

    #[test]
    fn logical_assignment_names_a_function_only_for_a_bare_target() {
        let result = crate::driver::Driver::run_to_string(
            "function main() { let a, b; a ??= function () {}; (b) ??= function () {}; return a.name + '|' + b.name; }",
        )
        .expect("run");
        assert_eq!(result, "a|");
    }

    #[test]
    fn return_waiting_in_a_finally_survives_a_cancelled_inner_return() {
        let result = crate::driver::Driver::run_to_string(
            "function main() { function f() { try { return 42; } finally { do try { return 43; } finally { break; } while (0); } } function g() { try { try { return 1; } finally { } } finally { } } return f() + ',' + g(); }",
        )
        .expect("run");
        assert_eq!(result, "42,1");
    }

    #[test]
    fn body_var_arguments_is_apart_from_the_one_parameter_expressions_see() {
        let result = crate::driver::Driver::run_to_string(
            "function main() { function g(h = () => arguments) { var arguments = 0; return [arguments, h() === 0].join(); } function k(h = () => arguments) { var arguments; return h() === arguments; } return g() + '|' + k(); }",
        )
        .expect("run");
        assert_eq!(result, "0,false|true");
    }

    #[test]
    fn function_own_undefined_property_hides_the_inherited_one() {
        let result = crate::driver::Driver::run_to_string(
            "function main() { var f = function () {}; Object.defineProperty(f, 'toString', { value: undefined }); var key = 'toString'; return typeof f.toString + typeof f[key] + typeof Reflect.get(f, key); }",
        )
        .expect("run");
        assert_eq!(result, "undefinedundefinedundefined");
    }

    #[test]
    fn with_binding_deleted_before_the_read_gives_undefined() {
        let result = crate::driver::Driver::run_to_string(
            "function main() { var env = { binding: 0, get [Symbol.unscopables]() { delete env.binding; return null; } }; var result = 1; with (env) { result = binding; } return String(result); }",
        )
        .expect("run");
        assert_eq!(result, "undefined");
    }

    #[test]
    fn labelled_break_leaves_nested_loops_of_the_same_kind() {
        for (outer, inner) in [("while (1)", "while (1)"), ("while (1)", "do"), ("do", "do")] {
            let tail = |kind: &str| if kind == "do" { " while (0);" } else { "" };
            let src = format!(
                "function main() {{ let n = 0; a: {outer} {{ n += 1; {inner} {{ n += 10; break a; }}{} n += 100; }}{} return n; }}",
                tail(inner),
                tail(outer)
            );
            let result = crate::driver::Driver::run(&src).expect("run");
            assert_eq!(result, 11, "{src}");
        }
    }

    #[test]
    fn for_of_names_the_iterated_expression_in_not_iterable_errors() {
        let result = crate::driver::Driver::run_to_string(
            "function main() { let e = { p: {} }; try { for (const x of e.p) {} } catch (err) { return String(err); } return 'none'; }",
        )
        .expect("run");
        assert!(result.contains("e.p is not iterable"), "got {result}");
    }

    #[test]
    fn regexp_call_returns_its_argument_and_new_copies_it() {
        let result = crate::driver::Driver::run(
            "function main() { let p = /a/g; let r = 0; if (RegExp(p) === p) r += 1; if (new RegExp(p) !== p) r += 2; if (RegExp(p, 'i') !== p) r += 4; if (p.constructor === RegExp) r += 8; return r; }",
        )
        .expect("run");
        assert_eq!(result, 15, "RegExp(re) is re, new RegExp(re) is a copy, RegExp.prototype.constructor is RegExp");
    }

    #[test]
    fn lower_prop_assignment() {
        let result = crate::driver::Driver::run(
            "function main() { let o = { x: 0 }; o.x = 42; return o.x; }",
        )
        .expect("run");
        assert_eq!(
            result, 42,
            "property assignment should mutate and read back"
        );
    }

    #[test]
    fn lower_computed_prop() {
        let result =
            crate::driver::Driver::run("function main() { let a = [10, 20, 30]; return a[1]; }")
                .expect("run");
        assert_eq!(result, 20, "a[1] should be 20");
    }

    #[test]
    fn lower_computed_prop_assignment() {
        let result = crate::driver::Driver::run(
            "function main() { let a = [1, 2, 3]; a[1] = 99; return a[1]; }",
        )
        .expect("run");
        assert_eq!(result, 99, "a[1] = 99 should mutate and read back");
    }

    #[test]
    fn lower_rest_param() {
        let result = crate::driver::Driver::run(
            "function sum(a, b, ...rest) { var s = a + b; for (var i = 0; i < rest.length; i++) { s = s + rest[i]; } return s; } function main() { return sum(1, 2, 3, 4); }",
        )
        .expect("run");
        assert_eq!(result, 10, "rest params should collect remaining args");
    }

    #[test]
    fn lower_prefix_and_postfix_update() {
        let result = crate::driver::Driver::run(
            "function main() { let x = 1; let a = ++x; let b = x++; return a * 100 + b * 10 + x; }",
        )
        .expect("run");
        assert_eq!(
            result, 223,
            "prefix returns updated value while postfix returns previous value"
        );
    }

    #[test]
    fn lower_destructuring() {
        let result = crate::driver::Driver::run(
            "function main() { let obj = { x: 1, y: 2 }; let { x, y } = obj; return x + y; }",
        )
        .expect("run");
        assert_eq!(result, 3, "object destructuring");

        let result = crate::driver::Driver::run(
            "function main() { let arr = [10, 20]; let [a, b] = arr; return a + b; }",
        )
        .expect("run");
        assert_eq!(result, 30, "array destructuring");
    }

    #[test]
    fn private_members_are_hidden_from_reflection() {
        let result = crate::driver::Driver::run(
            "function main() { class C { #x = 1; y = 2; #m() {} } var c = new C(); return Object.keys(c).length * 100 + JSON.stringify(c).length * 10 + (Object.prototype.hasOwnProperty.call(c, '#x') ? 1 : 0); }",
        )
        .expect("run");
        assert_eq!(result, 1 * 100 + 7 * 10, "only y is visible");
    }

    #[test]
    fn lower_yield_star_delegates_next_and_throw() {
        let result = crate::driver::Driver::run(
            "function main() { function* c() { yield 7; return 9; } function* o() { var r = yield* c(); return r; } var g = o(); var a = g.next().value; var b = g.next(); return a * 10 + b.value; }",
        )
        .expect("run");
        assert_eq!(result, 79, "value of the inner result and its return value");

        let result = crate::driver::Driver::run(
            "function main() { function* i() { try { yield 1; } catch (e) { yield e + 1; } } function* o() { yield* i(); } var g = o(); g.next(); return g.throw(5).value; }",
        )
        .expect("run");
        assert_eq!(result, 6, "throw is forwarded to the inner iterator");
    }

    #[test]
    fn lower_generator_return_runs_finally() {
        let result = crate::driver::Driver::run(
            "function main() { var log = 0; function* g() { try { yield 1; } finally { log = log + 10; } } var it = g(); it.next(); var r = it.return(7); return log * 100 + r.value; }",
        )
        .expect("run");
        assert_eq!(result, 1007, "return runs the finally and returns its value");

        let result = crate::driver::Driver::run(
            "function main() { var log = 0; function* g() { try { yield 1; } finally { yield 2; log = 5; } } var it = g(); it.next(); var a = it.return(3).value; var b = it.next(); return a * 1000 + b.value * 100 + log * 10 + (b.done ? 1 : 0); }",
        )
        .expect("run");
        assert_eq!(result, 2351, "yield inside finally pauses the return");

        let result = crate::driver::Driver::run(
            "function main() { function* g() { try { yield 1; } catch (e) { return 4; } finally { return 9; } } var it = g(); it.next(); var r = it.return(3); return r.value * 10 + (r.done ? 1 : 0); }",
        )
        .expect("run");
        assert_eq!(result, 91, "return in finally overrides the return value");
    }

    #[test]
    fn lower_for_of_closes_iterator_on_exit() {
        let counting = "var it = { [Symbol.iterator]() { var i = 0; return { next() { i++; return { value: i, done: i > 3 }; }, return() { log = log + 1; return {}; } }; } };";
        let cases = [
            (format!("function main() {{ var log = 0; {counting} for (var x of it) {{ break; }} return log; }}"), 1, "break closes"),
            (format!("function main() {{ var log = 0; {counting} function f() {{ for (var x of it) {{ return 5; }} }} var r = f(); return r * 10 + log; }}"), 51, "return closes"),
            (format!("function main() {{ var log = 0; {counting} for (var x of it) {{ continue; }} return log; }}"), 0, "normal end does not close"),
            (format!("function main() {{ var log = 0; {counting} outer: for (var a of [1, 2]) {{ for (var x of it) {{ continue outer; }} }} return log; }}"), 2, "labelled continue closes"),
            ("function main() { var log = 0; function* g() { try { yield 1; yield 2; } finally { log = log + 10; } } for (var x of g()) { break; } return log; }".to_string(), 10, "generator finally runs on break"),
        ];
        for (source, expected, what) in cases {
            let result = crate::driver::Driver::run(&source).expect("run");
            assert_eq!(result, expected, "{what}");
        }

        let result = crate::driver::Driver::run(
            "function main() { var log = 0; var it = { [Symbol.iterator]() { return { next() { return { value: 1, done: false }; }, return() { log = log + 1; throw 100; } }; } }; var e = 0; try { for (var x of it) { throw 9; } } catch (err) { e = err; } return e * 10 + log; }",
        )
        .expect("run");
        assert_eq!(result, 91, "a throw in the body wins over errors from return()");
    }

    #[test]
    fn array_results_keep_the_subclass() {
        let result = crate::driver::Driver::run(
            "function main() { class A extends Array {} var a = new A(); a.push(1, 2, 3); return (a.slice(1) instanceof A ? 1 : 0) + (a.concat([4]) instanceof A ? 2 : 0) + (a.map(function (x) { return x; }) instanceof A ? 4 : 0) + (a.filter(function (x) { return x > 1; }) instanceof A ? 8 : 0) + (a.filter(function (x) { return x > 1; }).length * 16); }",
        )
        .expect("run");
        assert_eq!(result, 15 + 32, "slice, concat, map and filter keep the subclass");
        let result = crate::driver::Driver::run(
            "function main() { var own = Object.create(Array.prototype); var a = [1, 2]; Object.setPrototypeOf(a, own); return Object.getPrototypeOf(a.map(function (x) { return x; })) === Array.prototype ? 1 : 0; }",
        )
        .expect("run");
        assert_eq!(result, 1, "a patched prototype alone makes plain arrays");
    }

    #[test]
    fn lower_array_pattern_closes_iterator_on_abrupt_completion() {
        let counting = "var it = { [Symbol.iterator]() { return { next() { return { value: undefined, done: false }; }, return() { log = log + 1; return {}; } }; } };";
        let cases = [
            (format!("function main() {{ var log = 0; {counting} var e = 0; try {{ var [x = (function() {{ throw 7; }})()] = it; }} catch (err) {{ e = err; }} return e * 10 + log; }}"), 71, "a throwing default closes"),
            (format!("function main() {{ var log = 0; {counting} function* g() {{ var [x = yield] = it; }} var gen = g(); gen.next(); gen.return(5); return log; }}"), 1, "a return at a yield in a default closes"),
            (format!("function main() {{ var log = 0; {counting} var e = 0; var broken = {{ [Symbol.iterator]() {{ return {{ next() {{ throw 3; }}, return() {{ log = log + 1; return {{}}; }} }}; }} }}; try {{ var [x] = broken; }} catch (err) {{ e = err; }} return e * 10 + log; }}"), 30, "a throwing next does not close"),
        ];
        for (source, expected, what) in cases {
            let result = crate::driver::Driver::run(&source).expect("run");
            assert_eq!(result, expected, "{what}");
        }
    }

    #[test]
    fn lower_array_destructuring_uses_iterator() {
        let result = crate::driver::Driver::run(
            "function main() { let it = { [Symbol.iterator]() { let i = 0; return { next() { i++; return { value: i * 10, done: i > 2 }; } }; } }; let [a, b] = it; return a + b; }",
        )
        .expect("run");
        assert_eq!(result, 30, "custom iterable");

        let result = crate::driver::Driver::run(
            "function main() { let [a, b] = new Set([1, 2]); let [c, ...d] = new Set([3, 4, 5]); return a * 1000 + b * 100 + c * 10 + d.length; }",
        )
        .expect("run");
        assert_eq!(result, 1000 * 1 + 100 * 2 + 10 * 3 + 2, "set and rest");

        let result = crate::driver::Driver::run(
            "function main() { let closed = 0; let it = { [Symbol.iterator]() { return { next() { return { value: 1, done: false }; }, return() { closed++; return {}; } }; } }; let [x] = it; let [, ] = it; return closed; }",
        )
        .expect("run");
        assert_eq!(result, 2, "close after unfinished patterns");

        let result = crate::driver::Driver::run(
            "function main() { let closed = 0; let it = { [Symbol.iterator]() { return { next() { return { value: 1, done: true }; }, return() { closed++; return {}; } }; } }; let [x] = it; return closed; }",
        )
        .expect("run");
        assert_eq!(result, 0, "exhausted iterator is not closed");
    }

    #[test]
    fn lower_destructuring_assignment() {
        let result = crate::driver::Driver::run(
            "function main() { var a, b; var o = { a: 1, b: 2 }; ({ a, b } = o); return a + b; }",
        )
        .expect("run");
        assert_eq!(result, 3, "object destructuring assignment");

        let result = crate::driver::Driver::run(
            "function main() { var x, y; var arr = [10, 20]; [x, y] = arr; return x + y; }",
        )
        .expect("run");
        assert_eq!(result, 30, "array destructuring assignment");
    }

    #[test]
    fn lower_for_of_destructuring_default_function_name() {
        let result = crate::driver::Driver::run(
            "function main() { var fn; for ({ x: fn = function() {} } of [{}]) { if (fn.name === 'fn') return 1; if (fn.name === undefined) return 2; return 3; } return 0; }",
        )
        .expect("run");
        assert_eq!(
            result, 1,
            "anonymous default initializer should get binding name"
        );

        let result = crate::driver::Driver::run(
            "function main() { var named, anon; for ({ x: named = function x() {}, x: anon = function() {} } of [{}]) { return (named.name === 'x' && anon.name === 'anon') ? 1 : 0; } return 0; }",
        )
        .expect("run");
        assert_eq!(
            result, 1,
            "named function keeps explicit name while anonymous gets binding name"
        );

        let result = crate::driver::Driver::run(
            "function main() { var cover, noName; for ({ x: cover = (function() {}), x: noName = (0, function() {}) } of [{}]) { return (cover.name === 'cover' && noName.name !== 'noName') ? 1 : 0; } return 0; }",
        )
        .expect("run");
        assert_eq!(
            result, 1,
            "cover parenthesized anonymous gets name, comma expression does not"
        );
    }

    #[test]
    fn lower_arrow_function() {
        let result = crate::driver::Driver::run(
            "function main() { var add = (a, b) => a + b; return add(3, 4); }",
        )
        .expect("run");
        assert_eq!(result, 7, "arrow function (a,b) => a+b");

        let result = crate::driver::Driver::run(
            "function main() { var double = x => x * 2; return double(5); }",
        )
        .expect("run");
        assert_eq!(result, 10, "arrow function x => x*2");

        let result =
            crate::driver::Driver::run("function main() { var k = () => 42; return k(); }")
                .expect("run");
        assert_eq!(result, 42, "arrow function () => 42");

        let result = crate::driver::Driver::run(
            "function main() { var inc = (x) => { return x + 1; }; return inc(10); }",
        )
        .expect("run");
        assert_eq!(result, 11, "arrow function with block body");
    }

    #[test]
    fn lower_arrow_function_closure_capture() {
        let result = crate::driver::Driver::run(
            "function main() { let base = 3; let addBase = (x) => x + base; return addBase(4); }",
        )
        .expect("run");
        assert_eq!(
            result, 7,
            "arrow function should capture outer local variable"
        );
    }

    #[test]
    fn lower_function_expression_closure_capture() {
        let result = crate::driver::Driver::run(
            "function main() { let base = 5; let addBase = function(x) { return x + base; }; return addBase(6); }",
        )
        .expect("run");
        assert_eq!(
            result, 11,
            "function expression should capture outer local variable"
        );
    }

    #[test]
    fn lower_annex_b_iife_collects_outer_capture_names() {
        let mut parser = Parser::new(
            "function main() {
                function __test__() {
                    var initialBV, currentBV, varBinding;
                    (function() {
                        if (true) function f() { initialBV = f; f = 123; currentBV = f; return 'decl'; }
                        varBinding = f;
                        f();
                    }());
                    return 0;
                }
                return __test__();
            }",
        );
        let script = parser.parse().expect("parse");
        let funcs = script_to_hir(&script).expect("lower");
        let has_iife_capture = funcs.iter().any(|function| {
            function.name.is_none()
                && function
                    .captured_names
                    .iter()
                    .any(|captured_name| captured_name == "varBinding")
        });
        assert!(
            has_iife_capture,
            "expected IIFE to capture varBinding from outer function"
        );
    }

    #[test]
    fn lower_annex_b_iife_bytecode_keeps_outer_capture_names() {
        let mut parser = Parser::new(
            "function main() {
                function __test__() {
                    var initialBV, currentBV, varBinding;
                    (function() {
                        if (true) function f() { initialBV = f; f = 123; currentBV = f; return 'decl'; }
                        varBinding = f;
                        f();
                    }());
                    return 0;
                }
                return __test__();
            }",
        );
        let script = parser.parse().expect("parse");
        let hir_functions = script_to_hir(&script).expect("lower");
        let compiled_functions = crate::ir::compile_functions(&hir_functions);
        let test_chunk_has_var_binding_local = compiled_functions.iter().any(|compiled_function| {
            if compiled_function.name.as_deref() != Some("__test__") {
                return false;
            }
            compiled_function
                .chunk
                .named_locals
                .iter()
                .find(|(local_name, _)| local_name == "varBinding")
                .is_some_and(|(_, slot)| *slot < compiled_function.chunk.num_locals)
        });
        assert!(
            test_chunk_has_var_binding_local,
            "expected __test__ chunk to have varBinding local slot"
        );
        let has_iife_capture = compiled_functions.iter().any(|compiled_function| {
            compiled_function.name.is_none()
                && compiled_function
                    .chunk
                    .captured_names
                    .iter()
                    .any(|captured_name| captured_name == "varBinding")
                && compiled_function
                    .chunk
                    .captured_names
                    .iter()
                    .any(|captured_name| captured_name == "initialBV")
                && compiled_function
                    .chunk
                    .captured_names
                    .iter()
                    .any(|captured_name| captured_name == "currentBV")
                && compiled_function
                    .chunk
                    .named_locals
                    .iter()
                    .any(|(local_name, _)| local_name == "varBinding")
        });
        assert!(
            has_iife_capture,
            "expected IIFE bytecode chunk to capture varBinding from outer function"
        );
    }

    #[test]
    fn lower_annex_b_iife_block_scoping_propagates_outer_bindings() {
        let result = crate::driver::Driver::run(
            "function main() {
                function __test__() {
                    var initialBV, currentBV, varBinding;
                    (function() {
                        if (true) function f() { initialBV = f; f = 123; currentBV = f; return 'decl'; }
                        varBinding = f;
                        f();
                    }());
                    if (typeof varBinding !== 'function') return 10;
                    if (typeof initialBV !== 'function') return 20;
                    if (currentBV !== 123) return 30;
                    if (varBinding() !== 'decl') return 40;
                    return 1;
                }
                return __test__();
            }",
        )
        .expect("run");
        assert_eq!(
            result, 1,
            "IIFE should update outer bindings for Annex B block-scoped function semantics"
        );
    }

    #[test]
    fn lower_global_this() {
        let result = crate::driver::Driver::run(
            "function main() { globalThis.x = 42; return globalThis.x; }",
        )
        .expect("run");
        assert_eq!(result, 42, "globalThis.x should work");

        let result = crate::driver::Driver::run(
            "function main() { return typeof globalThis === 'object' ? 1 : 0; }",
        )
        .expect("run");
        assert_eq!(result, 1, "typeof globalThis === 'object'");
    }

    #[test]
    fn lower_comparison_ops() {
        let result = crate::driver::Driver::run(
            "function main() { if (1 !== 2) return 1; if (5 > 4) return 2; if (3 >= 3) return 3; if (1 <= 2) return 4; return 0; }",
        )
        .expect("run");
        assert_eq!(result, 1, "!==, >, >=, <= should work");
    }

    #[test]
    fn lower_instanceof() {
        let result = crate::driver::Driver::run(
            "function main() { var arr = [1, 2]; return arr instanceof Array ? 1 : 0; }",
        )
        .expect("run");
        assert_eq!(result, 1, "array instanceof Array");

        let result = crate::driver::Driver::run(
            "function main() { var e = new Error('test'); return e instanceof Error ? 1 : 0; }",
        )
        .expect("run");
        assert_eq!(result, 1, "Error instanceof Error");

        let result = crate::driver::Driver::run(
            "function main() { var obj = {}; return obj instanceof Array ? 1 : 0; }",
        )
        .expect("run");
        assert_eq!(result, 0, "plain object not instanceof Array");
    }

    #[test]
    fn lower_logical_and_or() {
        let result = crate::driver::Driver::run("function main() { return 1 && 2; }").expect("run");
        assert_eq!(result, 2, "1 && 2 should short-circuit to 2");

        let result =
            crate::driver::Driver::run("function main() { return 0 && 99; }").expect("run");
        assert_eq!(result, 0, "0 && 99 should short-circuit to 0");

        let result = crate::driver::Driver::run("function main() { return 0 || 1; }").expect("run");
        assert_eq!(result, 1, "0 || 1 should return 1");

        let result =
            crate::driver::Driver::run("function main() { return 1 || 99; }").expect("run");
        assert_eq!(result, 1, "1 || 99 should short-circuit to 1");
    }

    #[test]
    fn lower_string_literal() {
        let result = crate::driver::Driver::run("function main() { print(\"hello\"); return 0; }")
            .expect("run");
        assert_eq!(result, 0);
    }

    #[test]
    fn lower_template_literal() {
        let result =
            crate::driver::Driver::run("function main() { return `hello`.length; }").expect("run");
        assert_eq!(result, 5, "simple template literal length");

        let result = crate::driver::Driver::run(
            "function main() { var x = 42; var s = `x = ${x}`; return s.length; }",
        )
        .expect("run");
        assert_eq!(result, 6, "template with expression: 'x = 42' length");

        let result =
            crate::driver::Driver::run("function main() { var s = `a` + `b`; return s.length; }")
                .expect("run");
        assert_eq!(result, 2, "template concatenation length");
    }

    #[test]
    fn lower_try_finally() {
        let err = crate::driver::Driver::run(
            "function main() { let x = 0; try { throw 42; } finally { x = 1; } return x; }",
        )
        .unwrap_err();
        let msg = format!("{:?}", err);
        assert!(
            msg.contains("42") || msg.contains("uncaught"),
            "throw should propagate after finally: {}",
            msg
        );
    }

    #[test]
    fn lower_try_catch_finally() {
        let result = crate::driver::Driver::run(
            "function main() { try { throw 42; } catch (e) { return e; } finally { } return 0; }",
        )
        .expect("run");
        assert_eq!(result, 42, "try/catch/finally: catch returns e");
    }

    #[test]
    fn lower_try_catch() {
        let result = crate::driver::Driver::run(
            "function main() { try { throw 42; } catch (e) { return e; } return 0; }",
        )
        .expect("run");
        assert_eq!(result, 42, "try/catch should catch and return thrown value");
    }

    #[test]
    fn lower_try_optional_catch_binding() {
        let result = crate::driver::Driver::run(
            "function main() { try { throw 1; } catch { return 42; } return 0; }",
        )
        .expect("run");
        assert_eq!(
            result, 42,
            "try/catch without param should catch and return"
        );
    }

    #[test]
    fn lower_throw() {
        let err = crate::driver::Driver::run("function main() { throw 42; }").unwrap_err();
        let msg = format!("{:?}", err);
        assert!(
            msg.contains("42") || msg.contains("uncaught"),
            "throw 42 should produce error: {}",
            msg
        );
    }

    #[test]
    fn typeof_an_undeclared_name_is_undefined() {
        let top = crate::driver::Driver::run(
            "function main() { return typeof notDeclaredAnywhere === 'undefined' ? 1 : 0; }",
        )
        .expect("run");
        assert_eq!(top, 1);
        let nested = crate::driver::Driver::run(
            "function main() { function inner() { return typeof document; } return inner() === 'undefined' ? 1 : 0; }",
        )
        .expect("run");
        assert_eq!(nested, 1);
    }

    #[test]
    fn lower_typeof() {
        let result = crate::driver::Driver::run(
            "function main() { return (typeof 42 === \"number\") ? 1 : 0; }",
        )
        .expect("run");
        assert_eq!(result, 1, "typeof 42 should be \"number\"");
    }

    #[test]
    fn lower_math_min_max() {
        let result = crate::driver::Driver::run("function main() { return Math.min(3, 1, 2); }")
            .expect("run");
        assert_eq!(result, 1, "Math.min(3,1,2) should be 1");
        let result = crate::driver::Driver::run("function main() { return Math.max(3, 1, 2); }")
            .expect("run");
        assert_eq!(result, 3, "Math.max(3,1,2) should be 3");
    }

    #[test]
    fn lower_json_parse_stringify() {
        let result = crate::driver::Driver::run(
            "function main() { let obj = JSON.parse('{\"a\":42}'); return obj.a; }",
        )
        .expect("run");
        assert_eq!(result, 42, "JSON.parse object property access");
        let result = crate::driver::Driver::run(
            "function main() { return JSON.parse(JSON.stringify(42)); }",
        )
        .expect("run");
        assert_eq!(result, 42, "JSON round-trip number");
    }

    #[test]
    fn lower_math_floor() {
        let result =
            crate::driver::Driver::run("function main() { return Math.floor(3.7); }").expect("run");
        assert_eq!(result, 3, "Math.floor(3.7) should return 3");
    }

    #[test]
    fn lower_math_abs() {
        let result =
            crate::driver::Driver::run("function main() { return Math.abs(-42); }").expect("run");
        assert_eq!(result, 42, "Math.abs(-42) should return 42");
    }

    #[test]
    fn lower_array_pop() {
        let result = crate::driver::Driver::run(
            "function main() { let a = [1, 2, 3]; let x = a.pop(); return x; }",
        )
        .expect("run");
        assert_eq!(result, 3, "a.pop() should return 3");
    }

    #[test]
    fn lower_ternary() {
        let result =
            crate::driver::Driver::run("function main() { return 1 ? 10 : 20; }").expect("run");
        assert_eq!(result, 10, "1 ? 10 : 20 should return 10");

        let result =
            crate::driver::Driver::run("function main() { return 0 ? 10 : 20; }").expect("run");
        assert_eq!(result, 20, "0 ? 10 : 20 should return 20");
    }

    #[test]
    fn lower_array_push() {
        let result = crate::driver::Driver::run(
            "function main() { let a = [1, 2]; a.push(3); return a.length; }",
        )
        .expect("run");
        assert_eq!(result, 3, "a.push(3) should make length 3");
    }

    #[test]
    fn lower_string_concat() {
        let result = crate::driver::Driver::run(
            "function main() { let s = \"a\" + \"b\"; print(s); return 0; }",
        )
        .expect("run");
        assert_eq!(result, 0);
    }

    #[test]
    fn lower_print() {
        let result =
            crate::driver::Driver::run("function main() { print(42); return 0; }").expect("run");
        assert_eq!(
            result, 0,
            "print should return undefined (coerced to 0), main returns 0"
        );
    }

    #[test]
    fn lower_nullish_coalescing() {
        let result =
            crate::driver::Driver::run("function main() { return null ?? 42; }").expect("run");
        assert_eq!(result, 42, "null ?? 42 should return 42");

        let result =
            crate::driver::Driver::run("function main() { return 0 ?? 99; }").expect("run");
        assert_eq!(result, 0, "0 ?? 99 should return 0 (0 is not nullish)");

        let result =
            crate::driver::Driver::run("function main() { let x; return x ?? 7; }").expect("run");
        assert_eq!(result, 7, "undefined ?? 7 should return 7");
    }

    #[test]
    fn lower_object_create() {
        let result = crate::driver::Driver::run(
            "function main() { let proto = { x: 10 }; let o = Object.create(proto); return o.x; }",
        )
        .expect("run");
        assert_eq!(result, 10, "Object.create(proto) inherits proto.x");
    }

    #[test]
    fn lower_object_create_null() {
        let result = crate::driver::Driver::run(
            "function main() { let o = Object.create(null); o.y = 42; return o.y; }",
        )
        .expect("run");
        assert_eq!(
            result, 42,
            "Object.create(null) creates object with no prototype"
        );
    }

    #[test]
    fn lower_array_is_array() {
        let result = crate::driver::Driver::run(
            "function main() { let a = [1, 2]; if (!Array.isArray(a)) return 0; if (Array.isArray({})) return 0; return 1; }",
        )
        .expect("run");
        assert_eq!(result, 1, "Array.isArray should detect arrays");
    }

    #[test]
    fn lower_object_keys() {
        let result = crate::driver::Driver::run(
            "function main() { let o = { a: 1, b: 2 }; let k = Object.keys(o); return k.length; }",
        )
        .expect("run");
        assert_eq!(result, 2, "Object.keys should return array of own keys");
    }

    #[test]
    fn lower_for_in() {
        let result = crate::driver::Driver::run(
            "function main() { let o = { x: 10, y: 20 }; let sum = 0; for (let k in o) { sum = sum + 1; } return sum; }",
        )
        .expect("run");
        assert_eq!(result, 2, "for-in should iterate over 2 keys");
    }

    #[test]
    fn lower_for_in_continue_advances_to_next_key() {
        let result = crate::driver::Driver::run(
            "function main() { let o = { a: 1, b: 2, c: 3 }; let n = 0; for (let k in o) { n = n + 1; if (n > 10) return 99; if (k === 'a') continue; } return n; }",
        )
        .expect("run");
        assert_eq!(result, 3, "continue in for-in should move to the next key");
    }

    #[test]
    fn lower_for_of() {
        let result = crate::driver::Driver::run(
            "function main() { let arr = [3, 7, 11]; let sum = 0; for (let v of arr) { sum = sum + v; } return sum; }",
        )
        .expect("run");
        assert_eq!(result, 21, "for-of should sum array elements");
    }

    #[test]
    fn lower_with_assigns_existing_object_property() {
        let result = crate::driver::Driver::run(
            "function main() { let o = { x: 1 }; with (o) { x = 7; } return o.x; }",
        )
        .expect("run");
        assert_eq!(result, 7, "with should assign existing object property");
    }

    #[test]
    fn lower_with_falls_back_to_outer_binding() {
        let result = crate::driver::Driver::run(
            "function main() { let o = {}; let foo = 1; with (o) { foo = 42; } return foo; }",
        )
        .expect("run");
        assert_eq!(result, 42, "with should fall back to outer binding");
    }

    #[test]
    fn lower_with_delete_identifier_deletes_binding_object_property() {
        let result = crate::driver::Driver::run(
            "function main() { let o = { x: 1 }; with (o) { delete x; } return o.x === undefined ? 1 : 0; }",
        )
        .expect("run");
        assert_eq!(
            result, 1,
            "delete identifier inside with should delete object property"
        );
    }

    #[test]
    fn lower_with_null_throws_type_error() {
        let result = crate::driver::Driver::run(
            "function main() { let caught = 0; try { with (null) {} } catch (e) { caught = e instanceof TypeError ? 1 : 0; } return caught; }",
        )
        .expect("run");
        assert_eq!(result, 1, "with(null) should throw TypeError");
    }

    #[test]
    fn lower_number_boolean() {
        let result = crate::driver::Driver::run(
            "function main() { if (!Boolean(1)) return 0; if (Boolean(0)) return 0; if (Number(\"42\") !== 42) return 0; return 1; }",
        )
        .expect("run");
        assert_eq!(result, 1, "Number and Boolean builtins");
    }

    #[test]
    fn lower_array_slice_concat() {
        let result = crate::driver::Driver::run(
            "function main() { let a = [1, 2, 3, 4]; let s = a.slice(1, 3); if (s.length !== 2) return 0; if (s[0] !== 2 || s[1] !== 3) return 0; let c = a.concat([5, 6]); if (c.length !== 6) return 0; return 1; }",
        )
        .expect("run");
        assert_eq!(result, 1, "Array.slice and Array.concat");
    }

    #[test]
    fn lower_string_length() {
        let result =
            crate::driver::Driver::run("function main() { let s = \"hello\"; return s.length; }")
                .expect("run");
        assert_eq!(result, 5, "string.length");
    }

    #[test]
    fn lower_object_assign() {
        let result = crate::driver::Driver::run(
            "function main() { let t = { a: 1 }; let s = { b: 2 }; Object.assign(t, s); if (t.a !== 1 || t.b !== 2) return 0; return 1; }",
        )
        .expect("run");
        assert_eq!(result, 1, "Object.assign copies properties");
    }

    #[test]
    fn lower_array_index_of() {
        let result = crate::driver::Driver::run(
            "function main() { let a = [10, 20, 30, 20]; if (a.indexOf(20) !== 1) return 0; if (a.indexOf(99) !== -1) return 0; return 1; }",
        )
        .expect("run");
        assert_eq!(result, 1, "Array.indexOf");
    }

    #[test]
    fn lower_string_index_of_slice() {
        let result = crate::driver::Driver::run(
            "function main() { let s = \"hello\"; if (s.indexOf(\"l\") !== 2) return 0; if (s.slice(1, 4) !== \"ell\") return 0; return 1; }",
        )
        .expect("run");
        assert_eq!(result, 1, "String.indexOf and String.slice");
    }

    #[test]
    fn lower_array_join() {
        let result = crate::driver::Driver::run(
            "function main() { let a = [1, 2, 3]; if (a.join() !== \"1,2,3\") return 0; if (a.join(\"-\") !== \"1-2-3\") return 0; return 1; }",
        )
        .expect("run");
        assert_eq!(result, 1, "Array.join");
    }

    #[test]
    fn lower_math_pow() {
        let result = crate::driver::Driver::run(
            "function main() { if (Math.pow(2, 3) !== 8) return 0; if (Math.pow(10, 2) !== 100) return 0; return 1; }",
        )
        .expect("run");
        assert_eq!(result, 1, "Math.pow");
    }

    #[test]
    fn lower_string_indexed_access() {
        let result = crate::driver::Driver::run(
            "function main() { let s = \"hello\"; if (s[0] !== \"h\") return 0; if (s[4] !== \"o\") return 0; if (s[99] !== undefined) return 0; return 1; }",
        )
        .expect("run");
        assert_eq!(result, 1, "str[i] indexed access");
    }

    #[test]
    fn lower_array_shift_unshift() {
        let result = crate::driver::Driver::run(
            "function main() { let a = [1, 2, 3]; let x = a.shift(); if (x !== 1) return 0; if (a.length !== 2) return 0; a.unshift(0); if (a[0] !== 0 || a.length !== 3) return 0; return 1; }",
        )
        .expect("run");
        assert_eq!(result, 1, "Array.shift and Array.unshift");
    }

    #[test]
    fn lower_array_reverse() {
        let result = crate::driver::Driver::run(
            "function main() { let a = [1, 2, 3]; let b = a.reverse(); if (a[0] !== 3 || a[1] !== 2 || a[2] !== 1) return 0; if (a !== b) return 0; return 1; }",
        )
        .expect("run");
        assert_eq!(result, 1, "Array.reverse mutates and returns self");
    }

    #[test]
    fn lower_array_fill() {
        let result = crate::driver::Driver::run(
            "function main() { let a = [1, 2, 3, 4, 5]; a.fill(0, 1, 4); if (a[0] !== 1 || a[1] !== 0 || a[2] !== 0 || a[3] !== 0 || a[4] !== 5) return 0; return 1; }",
        )
        .expect("run");
        assert_eq!(result, 1, "Array.fill");
    }

    #[test]
    fn lower_string_concat_split_trim() {
        let result = crate::driver::Driver::run(
            "function main() { let s = \"a\".concat(\"b\", \"c\"); if (s !== \"abc\") return 0; let parts = \"x-y-z\".split(\"-\"); if (parts.length !== 3 || parts[0] !== \"x\") return 0; let t = \"  hi  \".trim(); if (t !== \"hi\") return 0; return 1; }",
        )
        .expect("run");
        assert_eq!(result, 1, "String.concat, split, trim");
    }

    #[test]
    fn lower_string_to_lower_upper() {
        let result = crate::driver::Driver::run(
            "function main() { if (\"ABC\".toLowerCase() !== \"abc\") return 0; if (\"abc\".toUpperCase() !== \"ABC\") return 0; return 1; }",
        )
        .expect("run");
        assert_eq!(result, 1, "String.toLowerCase, toUpperCase");
    }

    #[test]
    fn lower_default_param() {
        let result = crate::driver::Driver::run(
            "function f(x, y) { return x + y; } function main() { return f(10, 5); }",
        )
        .expect("run");
        assert_eq!(result, 15, "two params");
        let result2 = crate::driver::Driver::run(
            "function f(x, y = 5) { return x + y; } function main() { return f(10); }",
        )
        .expect("run");
        assert_eq!(result2, 15, "default param y=5 when f(10) called");
    }

    #[test]
    fn lower_regex_literal() {
        let result =
            crate::driver::Driver::run(r#"function main() { let r = /a/; return r ? 1 : 0; }"#)
                .expect("run");
        assert_eq!(result, 1, "RegExp literal should create object");
    }

    #[test]
    fn lower_reg_exp_escape() {
        let result = crate::driver::Driver::run(
            r#"function main() { let s = RegExp.escape("."); if (s.length !== 2) return 0; let c = s.charAt(0); if (c.length !== 1) return 0; if (!RegExp.escape("a.b").includes(c)) return 0; return 1; }"#,
        )
        .expect("run");
        assert_eq!(result, 1, "RegExp.escape");
    }

    #[test]
    fn lower_includes() {
        let result = crate::driver::Driver::run(
            "function main() { if (!\"hello\".includes(\"ell\")) return 0; if (\"hello\".includes(\"x\")) return 0; let a = [1, 2, 3]; if (!a.includes(2)) return 0; if (a.includes(99)) return 0; return 1; }",
        )
        .expect("run");
        assert_eq!(result, 1, "String.includes and Array.includes");
    }

    #[test]
    fn lower_string_char_at() {
        let result = crate::driver::Driver::run(
            "function main() { if (\"hello\".charAt(0) !== \"h\") return 0; if (\"hello\".charAt(4) !== \"o\") return 0; if (\"hello\".charAt(99) !== \"\") return 0; if (\"hello\".charAt(-1) !== \"\") return 0; return 1; }",
        )
        .expect("run");
        assert_eq!(result, 1, "String.charAt");
    }

    #[test]
    fn lower_string_repeat() {
        let result = crate::driver::Driver::run(
            "function main() { if (\"ab\".repeat(3) !== \"ababab\") return 0; if (\"x\".repeat(0) !== \"\") return 0; if (\"hi\".repeat(1) !== \"hi\") return 0; return 1; }",
        )
        .expect("run");
        assert_eq!(result, 1, "String.repeat");
    }

    #[test]
    fn lower_math_ceil_round_sqrt() {
        let result = crate::driver::Driver::run(
            "function main() { if (Math.ceil(1.2) !== 2) return 0; if (Math.round(1.5) !== 2) return 0; if (Math.sqrt(9) !== 3) return 0; return 1; }",
        )
        .expect("run");
        assert_eq!(result, 1, "Math.ceil, round, sqrt");
    }

    #[test]
    fn lower_math_random() {
        let result = crate::driver::Driver::run(
            "function main() { let r = Math.random(); if (r < 0 || r >= 1) return 0; return 1; }",
        )
        .expect("run");
        assert_eq!(result, 1, "Math.random returns [0,1)");
    }

    #[test]
    fn lower_object_has_own_property() {
        let result = crate::driver::Driver::run(
            "function main() { let o = { x: 1 }; if (!o.hasOwnProperty(\"x\")) return 0; if (o.hasOwnProperty(\"y\")) return 0; return 1; }",
        )
        .expect("run");
        assert_eq!(result, 1, "Object.hasOwnProperty");
    }

    #[test]
    fn lower_map() {
        let result = crate::driver::Driver::run(
            "function main() { let m = new Map(); m.set(\"a\", 1); if (m.get(\"a\") !== 1) return 0; if (!m.has(\"a\")) return 0; if (m.size !== 1) return 0; return 1; }",
        )
        .expect("run");
        assert_eq!(result, 1, "Map set, get, has, size");
    }

    #[test]
    fn lower_set() {
        let result = crate::driver::Driver::run(
            "function main() { let s = new Set(); s.add(\"a\"); if (!s.has(\"a\")) return 0; if (s.size !== 1) return 0; return 1; }",
        )
        .expect("run");
        assert_eq!(result, 1, "Set add, has, size");
    }

    #[test]
    fn base_class_fields_run_before_parameter_defaults() {
        let result = crate::driver::Driver::run_to_string(
            "function main() { var log = []; class A { x = log.push('field'); constructor(a = log.push('param')) { log.push('body'); } } new A; class B { y = 5; constructor(a = this.y) { this.z = a; } } return log.join() + new B().z; }",
        );
        assert_eq!(result.unwrap(), "field,param,body5");
    }

    #[test]
    fn derived_field_initializer_eval_reads_super_property() {
        let result = crate::driver::Driver::run(
            "function main() { class A {} A.prototype.x = 5; class D extends A { f = eval('super.x'); g = (() => eval('super.x + 1'))(); } var d = new D(); return d.f * 10 + d.g; }",
        )
        .expect("run");
        assert_eq!(result, 56);
    }

    #[test]
    fn eval_names_private_members_of_enclosing_classes() {
        let result = crate::driver::Driver::run(
            "function main() { class O { #x = 1; m() { class I { #x = 2; n(o) { return eval('o.#x') + eval('(() => this.#x)()'); } } return new I().n(new I()); } } return new O().m(); }",
        )
        .expect("run");
        assert_eq!(result, 4);
    }

    #[test]
    fn eval_of_undeclared_private_name_is_syntax_error() {
        let result = crate::driver::Driver::run(
            "function main() { var ran = 0; class C { m() { try { eval('ran = 1; this.#y'); } catch (e) { return e instanceof SyntaxError ? 10 + ran : 99; } } } return new C().m(); }",
        )
        .expect("run");
        assert_eq!(result, 10);
    }

    #[test]
    fn object_rest_leaves_out_computed_keys_without_reading_them() {
        let result = crate::driver::Driver::run(
            "function main() { var reads = 0; var k = 'foo'; var src = { get foo() { reads++; return 1; }, bar: 2, baz: 3 }; var b, rest; ({ [k]: b, ...rest } = src); return reads * 100 + (rest.foo === undefined && !('foo' in rest) ? 10 : 0) + Object.keys(rest).length; }",
        )
        .expect("run");
        assert_eq!(result, 112);
    }

    #[test]
    fn object_rest_of_nullish_throws_type_error() {
        let result = crate::driver::Driver::run(
            "function main() { var rest; try { ({ ...rest } = null); } catch (e) { return e instanceof TypeError ? 1 : 2; } return 0; }",
        )
        .expect("run");
        assert_eq!(result, 1);
    }

    #[test]
    fn object_spread_reads_index_keys_first_and_defines_data_properties() {
        let result = crate::driver::Driver::run(
            "function main() { var order = ''; var o = { get z() { order += 'z'; }, get a() { order += 'a'; } }; Object.defineProperty(o, 1, { get: () => { order += '1'; }, enumerable: true }); Object.defineProperty(Object.prototype, 'q', { set(v) { order += 'setter'; }, configurable: true }); var copy = { ...o, ...{ q: 1 } }; delete Object.prototype.q; return (order === '1za' && Object.getOwnPropertyDescriptor(copy, 'q').value === 1) ? 1 : 0; }",
        )
        .expect("run");
        assert_eq!(result, 1);
    }

    #[test]
    fn plain_objects_add_and_compare_as_text() {
        let result = crate::driver::Driver::run(
            "function main() { var a = {}, b = {}; return (a + b === '[object Object][object Object]' ? 1 : 0) + (a + 1 === '[object Object]1' ? 2 : 0) + (a >= b ? 4 : 0) + (a < b ? 0 : 8); }",
        )
        .expect("run");
        assert_eq!(result, 15);
    }

    #[test]
    fn arithmetic_converts_left_operand_to_number_before_right_to_primitive() {
        let result = crate::driver::Driver::run(
            "function main() { var trace = ''; var l = { valueOf() { trace += 'l'; return Symbol(); } }; var r = { valueOf() { trace += 'r'; return 1; } }; try { l - r; } catch (e) { return e instanceof TypeError && trace === 'l' ? 1 : 0; } return 2; }",
        )
        .expect("run");
        assert_eq!(result, 1);
    }

    #[test]
    fn bigint_compares_with_prefixed_string() {
        let result = crate::driver::Driver::run(
            "function main() { return ('0x10' > 15n ? 1 : 0) + ('0x10' < 17n ? 2 : 0) + (16n == '0x10' ? 4 : 0) + ('1e3' < 1000n ? 0 : 8); }",
        )
        .expect("run");
        assert_eq!(result, 15);
    }

    #[test]
    fn with_reads_names_from_exotic_values_and_primitives() {
        let result = crate::driver::Driver::run(
            "function main() { var n = 0; with (new Map) { if (typeof size === 'number' && typeof get === 'function') n += 1; } with (Promise.resolve(1)) { if (then === Promise.prototype.then) n += 2; } with ('abc') { if (length === 3) n += 4; } with (function (a, b) {}) { if (length === 2 && typeof call === 'function') n += 8; } return n; }",
        )
        .expect("run");
        assert_eq!(result, 15);
    }

    #[test]
    fn spread_propagates_throw_of_iterator_getter() {
        let result = crate::driver::Driver::run(
            "function main() { var iter = {}; Object.defineProperty(iter, Symbol.iterator, { get() { throw new RangeError('x'); } }); var n = 0; try { [...iter]; } catch (e) { if (e instanceof RangeError) n += 1; } try { Math.max(...iter); } catch (e) { if (e instanceof RangeError) n += 2; } return n; }",
        )
        .expect("run");
        assert_eq!(result, 3);
    }

    #[test]
    fn update_of_name_in_with_object_writes_to_that_object() {
        let result = crate::driver::Driver::run(
            "function main() { var x = 0; var scope = { x: 5 }; with (scope) { x++; ++x; } return scope.x * 10 + x; }",
        )
        .expect("run");
        assert_eq!(result, 70);
    }

    #[test]
    fn eval_var_of_name_from_outer_function_makes_own_binding() {
        let result = crate::driver::Driver::run(
            "function main() { var x = 3; var inner = (function () { x += (eval('var x = 2;'), 1); return x; })(); return inner * 10 + x; }",
        )
        .expect("run");
        assert_eq!(result, 24);
    }

    #[test]
    fn assignment_keeps_reference_found_before_eval_declares_var() {
        let result = crate::driver::Driver::run(
            "function main() { var x = 0; var inner = (function () { x = (eval('var x;'), 1); return x === undefined ? 1 : 0; })(); return inner * 10 + x; }",
        )
        .expect("run");
        assert_eq!(result, 11);
    }

    #[test]
    fn function_expression_name_is_fixed_for_closures_and_eval() {
        let result = crate::driver::Driver::run(
            "function main() { var n = 0; var a = function B() { (() => { B = 1; })(); return B === a; }; if (a()) n += 1; var b = function B() { eval('B = 1'); B++; return B === b; }; if (b()) n += 2; var c = function B() { 'use strict'; try { (() => { B = 1; })(); } catch (e) { return e instanceof TypeError; } return false; }; if (c()) n += 4; var d = function B() { 'use strict'; try { eval('B = 1'); } catch (e) { return e instanceof TypeError; } return false; }; if (d()) n += 8; var e = function B() { 'use strict'; try { B++; } catch (x) { return x instanceof TypeError; } return false; }; if (e()) n += 16; return n; }",
        )
        .expect("run");
        assert_eq!(result, 31);
    }

    #[test]
    fn parameter_named_arguments_is_not_the_arguments_object() {
        let result = crate::driver::Driver::run(
            "function main() { function f(arguments) { return arguments; } var g = (arguments) => arguments; function h() { return (arguments) => arguments; } return f(1) * 100 + g(2) * 10 + h(5)(3); }",
        )
        .expect("run");
        assert_eq!(result, 123);
    }

    #[test]
    fn eval_in_arrow_parameters_declares_in_parameter_scope() {
        let result = crate::driver::Driver::run(
            "function main() { var x = 1; var probe; var f = (_ = (eval('var x = 5;'), probe = function () { return x; })) => {}; f(); return probe() * 10 + x; }",
        )
        .expect("run");
        assert_eq!(result, 51);
    }

    #[test]
    fn switch_expressions_are_outside_scope_of_case_bindings() {
        let result = crate::driver::Driver::run(
            "function main() { let x = 1; var a, b, c; switch (a = function () { return x; }, 0) { case b = function () { return x; }, 0: c = function () { return x; }; let x = 2; } return a() * 100 + b() * 10 + c(); }",
        )
        .expect("run");
        assert_eq!(result, 122);
    }

    #[test]
    fn builtin_subclasses_wrap_primitive_made_by_super() {
        let result = crate::driver::Driver::run(
            "function main() { class N extends Number {} class S extends String {} class B extends Boolean {} var f = Reflect.construct(Number, [7], N); return new N(40).valueOf() + f.valueOf() + new S('abc').length + (new B(true).valueOf() ? 100 : 0); }",
        )
        .expect("run");
        assert_eq!(result, 150);
    }

    #[test]
    fn class_constructors_refuse_caller_and_arguments() {
        let result = crate::driver::Driver::run(
            "function main() { class B {} class S extends B {} var n = 0; try { B.caller; } catch (e) { n += e instanceof TypeError ? 1 : 0; } try { S.arguments = 1; } catch (e) { n += e instanceof TypeError ? 10 : 0; } return n; }",
        )
        .expect("run");
        assert_eq!(result, 11);
    }

    #[test]
    fn with_ignores_primitive_unscopables() {
        let result = crate::driver::Driver::run(
            "function main() { var t = {}; var env = { toString: t }; env[Symbol.unscopables] = ''; with (env) { return toString === t ? 1 : 0; } }",
        )
        .expect("run");
        assert_eq!(result, 1);
    }

    #[test]
    fn arrow_parameter_eval_leaves_body_var_alone() {
        let result = crate::driver::Driver::run(
            "function main() { var f = (p = eval(\"var q = 'param'\")) => { var q = 'local'; return q === 'local' ? 1 : 0; }; return f(); }",
        )
        .expect("run");
        assert_eq!(result, 1);
    }

    #[test]
    fn lower_recursion_depth_cap() {
        let src = r#"
function recurse(n) {
  if (n <= 0) return 0;
  return recurse(n - 1) + 1;
}
function main() {
  return recurse(1001);
}
"#;
        let result = crate::driver::Driver::run(src);
        assert!(
            result.is_ok(),
            "deep recursion should succeed: {:?}",
            result
        );
        assert_eq!(result.unwrap(), 1001, "recurse(1001) should return 1001");
    }

    #[test]
    fn lower_iife() {
        let result = crate::driver::Driver::run(
            "function main() { return (function () { return 42; })(); }",
        )
        .expect("run");
        assert_eq!(result, 42, "IIFE should return 42");
    }

    #[test]
    fn lower_error_is_error() {
        let result = crate::driver::Driver::run(
            "function main() { let e = new Error(\"x\"); if (!Error.isError(e)) return 0; if (Error.isError(42)) return 0; if (Error.isError({})) return 0; return 1; }",
        )
        .expect("run");
        assert_eq!(result, 1, "Error.isError");
    }

    #[test]
    fn lower_error_builtin() {
        let result = crate::driver::Driver::run(
            "function main() { let e = new Error(\"fail\"); return e.message === \"fail\" ? 1 : 0; }",
        )
        .expect("run");
        assert_eq!(result, 1, "new Error(msg) should set message property");

        let result = crate::driver::Driver::run(
            "function main() { let e = Error(\"x\"); return e.message === \"x\" ? 1 : 0; }",
        )
        .expect("run");
        assert_eq!(
            result, 1,
            "Error(msg) as function call creates object with message"
        );
    }

    #[test]
    fn lower_method_call_this() {
        let result = crate::driver::Driver::run(
            "function main() { let o = { x: 10, get: function() { return this.x; } }; return o.get(); }",
        )
        .expect("run");
        assert_eq!(result, 10, "obj.method() should bind this to obj");
    }

    #[test]
    fn wrapped_decode_uri_component_try_catch_handlers() {
        let prelude = r#"
function Test262Error(message) { this.message = message || ""; }
function assert(mustBeTrue, message) { if (!mustBeTrue) throw new Test262Error(message || "fail"); }
function $DONOTEVALUATE() { throw "Test262: should not evaluate"; }
"#;
        let body = r#"
var result = true;
try {
  decodeURIComponent("%");
  result = false;
} catch (e) {
  if ((e instanceof URIError) !== true) { result = false; }
}
if (result !== true) { throw new Test262Error("fail"); }
"#;
        let wrapped = format!(
            "{}function __test__() {{\n{}\n}}\nfunction main() {{\n  __test__();\n  return 0;\n}}\n",
            prelude, body
        );
        assert_eq!(crate::driver::Driver::run(&wrapped).expect("run"), 0);
    }
}


/// Whether an object literal's member is a method that may use `super`.
fn uses_super(property: &ObjectPropertyOrSpread) -> bool {
    let ObjectPropertyOrSpread::Property(property) = property else { return false };
    let Expression::FunctionExpr(function) = &property.value else { return false };
    let span = function.span;
    function.is_method
        && function
            .source
            .as_ref()
            .and_then(|text| text.get(span.start.byte_offset as usize..span.end.byte_offset as usize))
            .is_none_or(|text| text.contains("super"))
}

/// Whether a function's own text can reach its `arguments` object: the name appears
/// in it (nested functions included, so the check is a safe over-approximation), or
/// it calls `eval`. Other functions get no arguments object per call.
/// Sloppy code that may call `eval` gets an object for the variables its evals declare, searched like the object of a `with`.
fn declare_eval_env(has_eval: bool, span: Span, strict: bool, ctx: &mut LowerCtx<'_>) {
    if strict || !has_eval {
        return;
    }
    op(ctx, HirOp::CallBuiltin { builtin: b("Eval", "newEnv"), argc: 0, span });
    let slot = alloc_slot(ctx);
    op(ctx, HirOp::StoreLocal { id: slot, span });
    let name = format!("{EVAL_ENV_PREFIX}{}", NEXT_SCOPED_NAME.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    ctx.locals.insert(name.clone(), slot);
    ctx.locals.insert(EVAL_ENV_NAME.to_string(), slot);
    ctx.with_object_slots.push(slot);
    ctx.with_binding_names.push(name);
    ctx.inherited_with_slot_count = ctx.with_object_slots.len();
}

const EVAL_ENV_NAME: &str = "%evalenv";
const EVAL_ENV_PREFIX: &str = "__liora_env_scope_slot_";

/// The parameters a read has to check against the `arguments` object.
fn mapped_params(names: &[String], simple: bool, strict: bool, source: &Option<std::rc::Rc<str>>, span: Span, ctx: &LowerCtx<'_>) -> Vec<(u32, i64)> {
    let escapes = source
        .as_ref()
        .and_then(|text| text.get(span.start.byte_offset as usize..span.end.byte_offset as usize))
        .is_some_and(crate::runtime::builtins::arguments_map::escapes);
    if strict || !simple || !escapes {
        return Vec::new();
    }
    names.iter().enumerate().rev().filter_map(|(index, name)| ctx.locals.get(name).map(|&slot| (slot, index as i64))).collect()
}

/// Loads parameter `slot` as `arguments` sees it, and keeps what was read.
fn load_mapped_param(slot: u32, index: i64, span: Span, ctx: &mut LowerCtx<'_>) -> bool {
    let Some(&object) = ctx.locals.get("arguments") else { return false };
    op(ctx, HirOp::LoadLocal { id: object, span });
    op(ctx, HirOp::LoadConst { value: HirConst::Int(index), span });
    op(ctx, HirOp::LoadLocal { id: slot, span });
    op(ctx, HirOp::CallBuiltin { builtin: b("Arguments", "mappedGet"), argc: 3, span });
    op(ctx, HirOp::Dup { span });
    op(ctx, HirOp::StoreLocal { id: slot, span });
    true
}

fn may_use_arguments(source: &Option<std::rc::Rc<str>>, span: Span) -> bool {
    match source.as_ref().and_then(|text| text.get(span.start.byte_offset as usize..span.end.byte_offset as usize)) {
        Some(body) => body.contains("arguments") || body.contains("eval"),
        // Made by the compiler: a default constructor, a module's body.
        None => false,
    }
}
