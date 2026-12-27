use crate::diagnostics::Span;
use crate::frontend::ast::*;
use crate::ir::hir::*;
use crate::runtime::builtins;
use crate::fast_hash::{HashMap, HashSet};
use std::rc::Rc;

fn b(category: &str, name: &str) -> u16 {
    builtins::resolve(category, name).unwrap_or_else(|| panic!("builtin {}::{}", category, name))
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
    "assert",
    "Test262Error",
    "$DONOTEVALUATE",
    "Function",
    "Promise",
    "global",
    "timeout",
    "Temporal",
    "Proxy",
    "Intl",
    "isSameValue",
    "testResult",
    "__isArray",
    "__defineProperty",
    "__getOwnPropertyDescriptor",
    "__getOwnPropertyNames",
    "__join",
    "__push",
    "__hasOwnProperty",
    "__propertyIsEnumerable",
    "nonIndexNumericPropertyName",
    "verifyProperty",
    "verifyCallableProperty",
    "isConfigurable",
    "isEnumerable",
    "isSameValue",
    "isWritable",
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
            }),
            CollectedFn::Arrow(af) => Cow::Owned(FunctionExprData {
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
            },
        };
        let default_ctor = make_default_ctor(&synthetic_ce, span);
        let default_ctor = with_instance_fields(default_ctor, &ClassExprData { id: class_id, span, name: None, superclass: synthetic_ce.superclass.clone(), body: body.clone() }, span);
        out.push((default_ctor.id, in_class(false, CollectedFn::Owned(default_ctor))));
    }
    // The constructor the pre-scan registers must be the one compile_class_expr
    // builds, with the instance field initializers already in its body.
    let fields_class = ClassExprData {
        id: class_id,
        span,
        name: None,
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
        body: body.clone(),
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
        return_slot: None,
        exception_regions: Vec::new(),
        current_loop_label: None,
        label_map: HashMap::default(),
        allow_function_captures: false,
        captured_names: Vec::new(),
        outer_binding_names: OuterNames::default(),
        with_binding_names: Vec::new(),
        inherited_with_slot_count: 0,
        strict,
        super_name: SUPER_NAME.to_string(),
        scalars: HashMap::default(),
    };
    for s in &block.body {
        let _ = compile_statement(s, &mut ctx)?;
    }
    ctx.blocks[ctx.current_block].terminator = HirTerminator::Return { span };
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
}

/// The bindings a nested function sees from one function: their names
/// (aliases' source names included) and the renamed block bindings among them.
#[derive(Clone, Default)]
struct VisibleSnapshot {
    names: Rc<HashSet<String>>,
    aliases: Rc<HashMap<String, String>>,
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
    /// The slot a `return` that leaves a `finally` keeps its value in.
    return_slot: Option<u32>,
    exception_regions: Vec<ExceptionRegion>,
    current_loop_label: Option<String>,
    label_map: HashMap<String, (HirBlockId, HirBlockId)>,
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
    if let Some(slot) = ctx.return_slot {
        return slot;
    }
    let slot = alloc_slot(ctx);
    ctx.return_slot = Some(slot);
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
                if !route_through_finally(ctx, ExitKind::Return, 0, 0, span) {
                    let slot = finally_return_slot(ctx);
                    let block = ctx.current_block;
                    ctx.blocks[block].ops.push(HirOp::LoadLocal { id: slot, span });
                    ctx.blocks[block].terminator = HirTerminator::Return { span };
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

/// Tells a direct `eval` here which slot names its source names mean.
fn emit_eval_scope(ctx: &mut LowerCtx<'_>, span: Span) {
    let mut aliases: Vec<(String, String)> = Vec::new();
    for scope in &ctx.locals.scopes {
        for (source, scoped) in scope {
            aliases.retain(|(name, _)| name != source);
            aliases.push((source.clone(), scoped.clone()));
        }
    }
    if !aliases.is_empty() {
        ctx.blocks[ctx.current_block].ops.push(HirOp::EvalScope { aliases, span });
    }
}

/// A fresh binding for each slot: closures made so far keep the old one.
fn renew_bindings(slots: &[u32], span: Span, ctx: &mut LowerCtx<'_>) {
    for &slot in slots {
        ctx.blocks[ctx.current_block].ops.push(HirOp::RenewBinding { slot, span });
    }
}

/// The catch clause: its parameter is bound only inside it.
fn compile_catch_body(body: &Statement, param: Option<&str>, slot: u32, ctx: &mut LowerCtx<'_>) -> Result<bool, LowerError> {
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
        op(ctx, HirOp::LoadConst { value: HirConst::String("Assignment to constant variable.".to_string()), span });
        op(ctx, HirOp::CallBuiltin { builtin: b("Error", "TypeError"), argc: 1, span });
        set_term(ctx, HirTerminator::Throw { span });
        let next = new_block(ctx, span);
        ctx.current_block = next as usize;
    }
    true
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
        Expression::Member(m) if is_super_member(m) => emit_super_store(m, effective_slot, ctx, span)?,
        Expression::Member(m) => {
            compile_expression(&m.object, ctx)?;
            // SetProp takes [value, obj] with the object on top and leaves the
            // value behind; the store is a statement here, so drop it.
            match &m.property {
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
                    compile_expression(key_expr, ctx)?;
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
        _ => {
            return Err(LowerError::Unsupported(
                "object pattern target must be identifier or member expression".to_string(),
                Some(span),
            ));
        }
    }
    Ok(())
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
            for (index, prop) in props.iter().enumerate() {
                if prop.rest {
                    // The source's own properties except the keys listed before:
                    // Object.assign into a new object, then delete those keys.
                    let excluded: Vec<String> = props[..index]
                        .iter()
                        .filter(|p| !p.rest && p.computed.is_none())
                        .map(|p| p.key.clone())
                        .collect();
                    let rest_slot = ctx.next_slot;
                    ctx.next_slot += 1;
                    ctx.blocks[ctx.current_block].ops.push(HirOp::NewObject { span });
                    ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal { id: rest_slot, span });
                    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal { id: rest_slot, span });
                    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal { id: source_slot, span });
                    ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                        builtin: b("Object", "assign"),
                        argc: 2,
                        span,
                    });
                    ctx.blocks[ctx.current_block].ops.push(HirOp::Pop { span });
                    for key in excluded {
                        ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal { id: rest_slot, span });
                        ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
                            value: HirConst::String(key),
                            span,
                        });
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Reflect", "deleteProperty"),
                            argc: 2,
                            span,
                        });
                        ctx.blocks[ctx.current_block].ops.push(HirOp::Pop { span });
                    }
                    match &prop.target {
                        ObjectPatternTarget::Ident(name) => {
                            store_name_from_slot(name, mode, missing_message, rest_slot, None, span, ctx)?;

                        }
                        ObjectPatternTarget::Expr(expr) => {
                            store_value_to_expression(expr, rest_slot, None, span, ctx)?;
                        }
                        ObjectPatternTarget::Pattern(_) => {
                            return Err(LowerError::Unsupported(
                                "nested object rest pattern".to_string(),
                                None,
                            ));
                        }
                    }
                    continue;
                }
                let value_slot = ctx.next_slot;
                ctx.next_slot += 1;
                ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
                    id: source_slot,
                    span,
                });
                if let Some(computed) = &prop.computed {
                    compile_expression(computed, ctx)?;
                    ctx.blocks[ctx.current_block].ops.push(HirOp::GetPropDyn { span });
                } else {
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
                        store_value_to_expression(
                            expr,
                            value_slot,
                            prop.default_init.as_deref(),
                            span,
                            ctx,
                        )?;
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
            });
            for (position, elem) in elems.iter().enumerate() {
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
                            store_value_to_expression(expr, value_slot, elem.default_init.as_deref(), span, ctx)?;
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
    op(ctx, HirOp::Pop { span });
    set_term(ctx, HirTerminator::Jump { target: end });

    ctx.current_block = end as usize;
}

/// `yield* iterable`, with the iterable on the stack. Each step calls the inner
/// iterator's `next` with what the generator was resumed with, and yields the
/// inner result's `value`. A resumption with `throw` is forwarded to the inner
/// iterator's `throw` method (the handler below). The expression's value is the
/// inner result's `value` once that result is done.
fn compile_yield_delegate(span: Span, ctx: &mut LowerCtx<'_>) {
    let is_async = ctx.async_generator;
    let iter = alloc_slot(ctx);
    let received = alloc_slot(ctx);
    let mode = alloc_slot(ctx);
    let exc_val = alloc_slot(ctx);
    let result = alloc_slot(ctx);
    let done = alloc_slot(ctx);
    let mode_cond = alloc_slot(ctx);
    let exc_slot = alloc_slot(ctx);
    let throw_fn = alloc_slot(ctx);
    let yielded = alloc_slot(ctx);

    let get_iterator = if is_async { "getAsyncIterator" } else { "getIterator" };
    op(ctx, HirOp::CallBuiltin { builtin: b("Iterator", get_iterator), argc: 1, span });
    op(ctx, HirOp::StoreLocal { id: iter, span });
    op(ctx, HirOp::LoadConst { value: HirConst::Undefined, span });
    op(ctx, HirOp::StoreLocal { id: received, span });
    op(ctx, HirOp::LoadConst { value: HirConst::Int(0), span });
    op(ctx, HirOp::StoreLocal { id: mode, span });

    let loop_head = new_block(ctx, span);
    let throw_block = new_block(ctx, span);
    let next_block = new_block(ctx, span);
    let check = new_block(ctx, span);
    let value_block = new_block(ctx, span);
    let yield_block = new_block(ctx, span);
    let handler = new_block(ctx, span);
    let done_block = new_block(ctx, span);
    let after = new_block(ctx, span);

    set_term(ctx, HirTerminator::Jump { target: loop_head });
    ctx.current_block = loop_head as usize;
    op(ctx, HirOp::LoadLocal { id: mode, span });
    op(ctx, HirOp::LoadConst { value: HirConst::Int(1), span });
    op(ctx, HirOp::StrictEq { span });
    op(ctx, HirOp::StoreLocal { id: mode_cond, span });
    set_term(ctx, HirTerminator::Branch { cond: mode_cond, then_block: throw_block, else_block: next_block });

    ctx.current_block = throw_block as usize;
    op(ctx, HirOp::LoadLocal { id: iter, span });
    op(ctx, HirOp::GetProp { key: "throw".to_string(), span });
    op(ctx, HirOp::StoreLocal { id: throw_fn, span });
    let call_throw = new_block(ctx, span);
    let missing = new_block(ctx, span);
    set_term(ctx, HirTerminator::BranchNullish { cond: throw_fn, then_block: missing, else_block: call_throw });

    ctx.current_block = missing as usize;
    op(ctx, HirOp::LoadConst { value: HirConst::String("The iterator does not provide a 'throw' method".to_string()), span });
    op(ctx, HirOp::CallBuiltin { builtin: b("Error", "TypeError"), argc: 1, span });
    set_term(ctx, HirTerminator::Throw { span });

    ctx.current_block = call_throw as usize;
    op(ctx, HirOp::LoadLocal { id: iter, span });
    op(ctx, HirOp::LoadLocal { id: throw_fn, span });
    op(ctx, HirOp::LoadLocal { id: exc_val, span });
    op(ctx, HirOp::CallMethod { argc: 1, span });
    if is_async {
        op(ctx, HirOp::Await { span });
    }
    op(ctx, HirOp::StoreLocal { id: result, span });
    set_term(ctx, HirTerminator::Jump { target: check });

    ctx.current_block = next_block as usize;
    op(ctx, HirOp::LoadLocal { id: iter, span });
    op(ctx, HirOp::Dup { span });
    op(ctx, HirOp::GetProp { key: "next".to_string(), span });
    op(ctx, HirOp::LoadLocal { id: received, span });
    op(ctx, HirOp::CallMethod { argc: 1, span });
    if is_async {
        op(ctx, HirOp::Await { span });
    }
    op(ctx, HirOp::StoreLocal { id: result, span });
    set_term(ctx, HirTerminator::Jump { target: check });

    ctx.current_block = check as usize;
    op(ctx, HirOp::LoadLocal { id: result, span });
    op(ctx, HirOp::CallBuiltin { builtin: b("Iterator", "checkResult"), argc: 1, span });
    op(ctx, HirOp::StoreLocal { id: result, span });
    op(ctx, HirOp::LoadLocal { id: result, span });
    op(ctx, HirOp::GetProp { key: "done".to_string(), span });
    op(ctx, HirOp::StoreLocal { id: done, span });
    set_term(ctx, HirTerminator::Branch { cond: done, then_block: done_block, else_block: value_block });

    // Reading `value` is not guarded: its errors leave the yield*.
    ctx.current_block = value_block as usize;
    op(ctx, HirOp::LoadLocal { id: result, span });
    op(ctx, HirOp::GetProp { key: "value".to_string(), span });
    op(ctx, HirOp::StoreLocal { id: yielded, span });
    set_term(ctx, HirTerminator::Jump { target: yield_block });

    // Only the yield is guarded: a throw resumed there goes to `handler`.
    ctx.current_block = yield_block as usize;
    op(ctx, HirOp::LoadLocal { id: yielded, span });
    op(ctx, HirOp::Yield { span });
    op(ctx, HirOp::StoreLocal { id: received, span });
    op(ctx, HirOp::LoadConst { value: HirConst::Int(0), span });
    op(ctx, HirOp::StoreLocal { id: mode, span });
    set_term(ctx, HirTerminator::Jump { target: loop_head });
    ctx.exception_regions.push(ExceptionRegion {
        try_entry_block: yield_block,
        handler_block: handler,
        catch_slot: exc_slot,
        is_finally: false,
    });

    ctx.current_block = handler as usize;
    op(ctx, HirOp::LoadLocal { id: exc_slot, span });
    op(ctx, HirOp::StoreLocal { id: exc_val, span });
    op(ctx, HirOp::LoadConst { value: HirConst::Int(1), span });
    op(ctx, HirOp::StoreLocal { id: mode, span });
    set_term(ctx, HirTerminator::Jump { target: loop_head });

    ctx.current_block = done_block as usize;
    op(ctx, HirOp::LoadLocal { id: result, span });
    op(ctx, HirOp::GetProp { key: "value".to_string(), span });
    set_term(ctx, HirTerminator::Jump { target: after });

    ctx.current_block = after as usize;
}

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
    match &decl.binding {
        crate::frontend::ast::Binding::Target(_) => {
            return Err(LowerError::Unsupported("member target in a declaration".to_string(), Some(decl.span)));
        }
        crate::frontend::ast::Binding::Ident(name) => {
            let slot = ctx.locals.slot_or_next(&name, &mut ctx.next_slot);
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
    for (idx, param) in params.iter().enumerate() {
        match param {
            Param::Default(_, default_expr)
            | Param::ObjectPatternDefault(_, default_expr)
            | Param::ArrayPatternDefault(_, default_expr) => {
                let param_slot = ctx.locals[&param_names[idx]];
                emit_default_param(param_slot, default_expr, ctx)?;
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
    let text = later.text;
    let place = (span.start.byte_offset, span.end.byte_offset);
    let chunk = super::BytecodeChunk {
        captured_names: captured.iter().map(|name| crate::runtime::heap::shapes::name(name)).collect(),
        is_generator: text.is_generator,
        is_async: text.is_async,
        is_strict: inherited_strict || later.strict,
        length: expected_argument_count(params),
        source_span: Some(super::bytecode::FunctionSource { start: place.0, end: place.1, text: source.clone(), native: false }),
        later: Some(Box::new(super::bytecode::LaterCode { text, declared, names_itself: false, made: Default::default() })),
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
    let outer = OuterNames::default().extended(VisibleSnapshot { names: Rc::new(names), aliases: Rc::new(aliases) });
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
            source: again.source,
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
        return_slot: None,
        exception_regions: Vec::new(),
        current_loop_label: None,
        label_map: HashMap::default(),
        allow_function_captures: true,
        captured_names: Vec::new(),
        outer_binding_names: outer_binding_names.unwrap_or_default(),
        with_binding_names: outer_with_binding_names.unwrap_or_default(),
        inherited_with_slot_count: 0,
        strict: function_is_strict,
        super_name: SUPER_NAME.to_string(),
        scalars: HashMap::default(),
    };
    inherit_outer_aliases(&mut ctx);

    let (param_names, pattern_params) = build_param_names_and_patterns(&f.params);
    let rest_param_index = f.params.iter().position(|p| p.is_rest()).map(|i| i as u32);
    for name in &param_names {
        ctx.locals.insert(name.clone(), ctx.next_slot);
        ctx.next_slot += 1;
    }
    if !ctx.locals.contains_key("arguments") && may_use_arguments(&f.source, f.span) {
        ctx.locals.insert("arguments".to_string(), ctx.next_slot);
        ctx.next_slot += 1;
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
    bind_this_for_arrows(&mut ctx, span, f.contains_arrow);
    bind_new_target_for_arrows(&mut ctx, span, f.contains_arrow);
    let mut hoisted_var_names = NameList::default();
    collect_hoisted_var_names_from_statement(&f.body, &mut hoisted_var_names);
    for hoisted_var_name in hoisted_var_names.names {
        ctx.locals.slot_or_next(&hoisted_var_name, &mut ctx.next_slot);
    }
    for with_binding_name in ctx.with_binding_names.clone() {
        if let Some(slot) = get_or_alloc_capture_slot(&mut ctx, &with_binding_name) {
            ctx.with_object_slots.push(slot);
        }
    }
    ctx.inherited_with_slot_count = ctx.with_object_slots.len();
    emit_param_preamble(&f.params, &param_names, &pattern_params, span, &mut ctx)?;
    if f.is_generator && !has_simple_parameter_list {
        ctx.blocks[ctx.current_block].ops.push(HirOp::MakeGenerator { span });
    }

    ctx.async_generator = f.is_async && f.is_generator;
    ctx.function_body = true;
    let _ = compile_statement(&f.body, &mut ctx)?;

    ctx.blocks[ctx.current_block].terminator = terminator_for_exit(&ctx);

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
        given_name: None,
        sealed: None,
        calls_by_index: false,
    })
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

fn compile_statement(stmt: &Statement, ctx: &mut LowerCtx<'_>) -> Result<bool, LowerError> {
    if crate::runtime::stack::is_low() {
        return Err(LowerError::Unsupported("statement nests too deeply".to_string(), Some(stmt.span())));
    }
    let head_names = loop_head_lexical_names(stmt);
    let switch_names = match stmt {
        Statement::Switch(s) => s.cases.iter().flat_map(|case| lexical_names_of(&case.body)).collect(),
        _ => Vec::new(),
    };
    if head_names.is_empty() && switch_names.is_empty() {
        return compile_statement_in_scope(stmt, ctx);
    }
    ctx.locals.push_scope();
    let mut slots = Vec::new();
    for name in head_names.iter().chain(&switch_names) {
        slots.push(ctx.locals.declare_scoped(name, &mut ctx.next_slot));
    }
    if !head_names.is_empty() {
        ctx.iteration_bindings = Some(slots);
    }
    let result = compile_statement_in_scope(stmt, ctx);
    ctx.iteration_bindings = None;
    ctx.locals.pop_scope();
    result
}

fn compile_statement_in_scope(stmt: &Statement, ctx: &mut LowerCtx<'_>) -> Result<bool, LowerError> {
    match stmt {
        Statement::Labeled(l) => {
            if let Some(wrapped_body) = wrap_annex_b_function_clause(&l.body, ctx.strict) {
                return compile_statement(&wrapped_body, ctx);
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
                let hit = compile_statement(&l.body, ctx)?;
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
        Statement::Block(b) if b.id == FIELD_INITS => {
            ctx.field_inits = Some(std::rc::Rc::new(b.body.clone()));
            return Ok(false);
        }
        Statement::Block(b) => {
            if std::mem::take(&mut ctx.function_body) {
                return compile_block(b, ctx);
            }
            ctx.locals.push_scope();
            let mut slots = Vec::new();
            for name in lexical_names_of(&b.body) {
                slots.push(ctx.locals.declare_scoped(&name, &mut ctx.next_slot));
            }
            // Entering the block again (a loop) makes its bindings anew.
            renew_bindings(&slots, b.span, ctx);
            for &slot in &slots {
                ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst { value: HirConst::Undefined, span: b.span });
                ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal { id: slot, span: b.span });
            }
            let result = compile_block(b, ctx);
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
    {
        {
            // Only a block that declares functions needs its own name map; others use the enclosing one.
            let has_fn_decls = b.body.iter().any(|s| matches!(s, Statement::FunctionDecl(_)));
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
                if let Statement::FunctionDecl(nested_function) = statement {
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
                    ctx.locals.slot_or_next(&nested_function.name, &mut ctx.next_slot);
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
                        for captured in nested_captures {
                            if !ctx.locals.contains_key(&captured) {
                                get_or_alloc_capture_slot(ctx, &captured);
                            }
                        }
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
                if let Statement::FunctionDecl(_) = s {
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
                ctx.finally_frames.push(FinallyFrame { depth: ctx.construct_exits.len(), exits: Vec::new(), continue_target: None });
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
                let finally_exits = compile_statement(finally_body, ctx)?;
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
                ctx.finally_frames.push(FinallyFrame { depth: ctx.construct_exits.len(), exits: Vec::new(), continue_target: None });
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
                let finally_exits = compile_statement(finally_body, ctx)?;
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
            ctx.blocks[ctx.current_block]
                .ops
                .push(HirOp::Pop { span: e.span });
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
            let with_slot = alloc_slot(ctx);
            op(
                ctx,
                HirOp::StoreLocal {
                    id: with_slot,
                    span: w.span,
                },
            );
            let with_binding_name = format!("__liora_with_scope_slot_{}", with_slot);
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

            const WHILE_EXIT_PLACEHOLDER: HirBlockId = u32::MAX - 3;
            loop_stack_push(ctx, loop_id, WHILE_EXIT_PLACEHOLDER);
            let loop_label = ctx.current_loop_label.take();
            if let Some(label) = loop_label.as_ref() {
                ctx.label_map
                    .insert(label.clone(), (loop_id, WHILE_EXIT_PLACEHOLDER));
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
                        if *target == WHILE_EXIT_PLACEHOLDER {
                            *target = exit_id;
                        }
                    }
                    HirTerminator::Branch { else_block, .. } => {
                        if *else_block == WHILE_EXIT_PLACEHOLDER {
                            *else_block = exit_id;
                        }
                    }
                    _ => {}
                }
            }
            if let Some(label) = loop_label
                && let Some((_, exit)) = ctx.label_map.get_mut(&label)
                && *exit == WHILE_EXIT_PLACEHOLDER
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

            const DOWHILE_EXIT_PLACEHOLDER: HirBlockId = u32::MAX - 4;
            loop_stack_push(ctx, cond_id, DOWHILE_EXIT_PLACEHOLDER);
            let loop_label = ctx.current_loop_label.take();
            if let Some(label) = loop_label.as_ref() {
                ctx.label_map
                    .insert(label.clone(), (cond_id, DOWHILE_EXIT_PLACEHOLDER));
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
                        if *target == DOWHILE_EXIT_PLACEHOLDER {
                            *target = exit_id;
                        }
                    }
                    HirTerminator::Branch { else_block, .. } => {
                        if *else_block == DOWHILE_EXIT_PLACEHOLDER {
                            *else_block = exit_id;
                        }
                    }
                    _ => {}
                }
            }
            if let Some(label) = loop_label
                && let Some((_, exit)) = ctx.label_map.get_mut(&label)
                && *exit == DOWHILE_EXIT_PLACEHOLDER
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
            let cond_slot = ctx.next_slot;
            ctx.next_slot += 1;
            let patch_start = ctx.blocks.len();

            if let Some(ref init) = f.init {
                compile_statement(init, ctx)?;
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

            // Get iterator from iterable, naming the expression for a TypeError
            compile_expression(&f.right, ctx)?;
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
            ctx.current_block = slow_next as usize;
            // Stack: [iter(receiver), iter(for getprop), "next"-method] → CallMethod(0) → result
            ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
                id: iter_slot,
                span: f.span,
            });
            ctx.blocks[ctx.current_block]
                .ops
                .push(HirOp::Dup { span: f.span });
            ctx.blocks[ctx.current_block].ops.push(HirOp::GetProp {
                key: "next".to_string(),
                span: f.span,
            });
            ctx.blocks[ctx.current_block].ops.push(HirOp::CallMethod {
                argc: 0,
                span: f.span,
            });
            if f.is_await {
                ctx.blocks[ctx.current_block]
                    .ops
                    .push(HirOp::Await { span: f.span });
            }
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
    if let Some(&slot) = ctx.locals.get(&name) {
        op(ctx, HirOp::LoadLocal { id: slot, span });
    } else if let Some(slot) = get_or_alloc_capture_slot(ctx, &name) {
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
    if name != NO_PARENT_NAME {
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
fn emit_super_store(member: &MemberExpr, value_slot: u32, ctx: &mut LowerCtx<'_>, span: Span) -> Result<(), LowerError> {
    emit_super_base(ctx, span);
    emit_member_key(&member.property, ctx, span)?;
    op(ctx, HirOp::LoadLocal { id: value_slot, span });
    emit_this(ctx, span)?;
    op(ctx, HirOp::CallBuiltin { builtin: b("Reflect", "set"), argc: 4, span });
    op(ctx, HirOp::Pop { span });
    Ok(())
}

fn is_super_member(member: &MemberExpr) -> bool {
    matches!(member.object.as_ref(), Expression::Super(_))
}

/// Pushes `new.target` for `span`, as the expression `new.target` would.
fn emit_new_target(ctx: &mut LowerCtx<'_>, span: Span) {
    if ctx.is_arrow && (ctx.locals.contains_key(NEW_TARGET_NAME) || ctx.outer_binding_names.contains(NEW_TARGET_NAME)) {
        let name = IdentifierExpr { id: NodeId(u32::MAX), span, name: NEW_TARGET_NAME.to_string() };
        let _ = compile_identifier_default(&name, ctx);
    } else if ctx.is_arrow {
        op(ctx, HirOp::LoadConst { value: HirConst::Undefined, span });
    } else {
        op(ctx, HirOp::LoadNewTarget { span });
    }
}

fn compile_super_call(
    args: &[CallArg],
    span: Span,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    if args_has_spread(args) {
        emit_new_target(ctx, span);
        op(ctx, HirOp::SetPendingNewTarget { span });
        let super_expr = Expression::Super(SuperExpr { id: NodeId(u32::MAX), span });
        let this_expr = Expression::This(ThisExpr { id: NodeId(u32::MAX), span });
        compile_call_with_spread(&super_expr, Some(&this_expr), args, None, ctx, span)?;
        return bind_super_result(ctx, span);
    }
    // super(...args) compiles to SuperClass.call(this, ...args)
    // CallMethod expects: [this_receiver, callee, arg1, ...] on stack
    // We need: super as receiver, super.call as callee, then this + user args
    emit_new_target(ctx, span);
    op(ctx, HirOp::SetPendingNewTarget { span });
    let super_slot = alloc_slot(ctx);
    load_super(ctx, span);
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
    op(ctx, HirOp::LoadThis { span });
    for arg in args {
        compile_call_arg(arg, ctx, span)?;
    }
    op(
        ctx,
        HirOp::CallMethod {
            argc: 1 + args.len() as u32,
            span,
        },
    );
    bind_super_result(ctx, span)
}

/// `this` is what `super(...)` gave, and it gets the class's instance fields.
fn bind_super_result(ctx: &mut LowerCtx<'_>, span: Span) -> Result<(), LowerError> {
    op(ctx, HirOp::BindSuperThis { span });
    refresh_arrow_this(ctx, span);
    if let Some(inits) = ctx.field_inits.clone() {
        for init in inits.iter() {
            compile_statement(init, ctx)?;
        }
    }
    Ok(())
}

fn compile_class_expr(ce: &ClassExprData, ctx: &mut LowerCtx<'_>) -> Result<(), LowerError> {
    let span = ce.span;

    // A class with a name binds it inside its own body, over any outer binding.
    let self_slot = ce.name.as_ref().map(|name| {
        ctx.locals.push_scope();
        let slot = alloc_slot(ctx);
        ctx.locals.bind_scoped(name, slot);
        slot
    });

    // The superclass gets its own scoped `__super__` binding, so the constructor
    // and methods of this class capture this class's parent, not a later class's.
    let has_super = ce.superclass.is_some();
    let outer_super_name = ctx.super_name.clone();
    let super_scope = if let Some(superclass_expr) = &ce.superclass {
        compile_expression(superclass_expr, ctx)?;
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

    compile_function_expr(&ctor_fe, ctx)?;
    // Stack: [..., ctor_fn]
    if let Some(slot) = self_slot {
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
        // Object.setPrototypeOf(proto, super.prototype) — makes instances inherit from super
        op(
            ctx,
            HirOp::LoadLocal {
                id: proto_slot,
                span,
            },
        ); // arg0: proto
        load_super(ctx, span);
        op(
            ctx,
            HirOp::GetProp {
                key: "prototype".to_string(),
                span,
            },
        ); // arg1: super.prototype
        op(
            ctx,
            HirOp::CallBuiltin {
                builtin: b("Object", "setPrototypeOf"),
                argc: 2,
                span,
            },
        );
        op(ctx, HirOp::Pop { span });
        // Object.setPrototypeOf(ctor, super) — static members are inherited too
        op(
            ctx,
            HirOp::LoadLocal {
                id: ctor_slot,
                span,
            },
        );
        load_super(ctx, span);
        op(
            ctx,
            HirOp::CallBuiltin {
                builtin: b("Object", "setPrototypeOf"),
                argc: 2,
                span,
            },
        );
        op(ctx, HirOp::Pop { span });
    }
    // Stack: [..., ctor_fn]

    // Install prototype methods and static members. Every method exists before the first static
    // field's value runs.
    let is_field = |member: &&ClassMember| matches!(member.kind, ClassMemberKind::Field(_));
    let methods = ce.body.members.iter().filter(|member| !is_field(member));
    for member in methods.chain(ce.body.members.iter().filter(is_field)) {
        // Skip constructor – already compiled above.
        if !member.is_static
            && let ClassMemberKey::Ident(name) = &member.key
            && name == "constructor"
        {
            continue;
        }

        match &member.kind {
            ClassMemberKind::Method(fe) => {
                ctx.next_static_home = member.is_static;
                compile_function_expr(fe, ctx)?;
                let method_slot = alloc_slot(ctx);
                op(
                    ctx,
                    HirOp::StoreLocal {
                        id: method_slot,
                        span,
                    },
                );

                match &member.key {
                    ClassMemberKey::Ident(name) | ClassMemberKey::PrivateIdent(name) => {
                        // SetProp needs [value, obj] with obj on top.
                        op(
                            ctx,
                            HirOp::LoadLocal {
                                id: method_slot,
                                span,
                            },
                        ); // value
                        if member.is_static {
                            op(
                                ctx,
                                HirOp::LoadLocal {
                                    id: ctor_slot,
                                    span,
                                },
                            ); // obj on top
                        } else {
                            op(
                                ctx,
                                HirOp::LoadLocal {
                                    id: proto_slot,
                                    span,
                                },
                            ); // obj on top
                        }
                        op(ctx, HirOp::DefineNext { span });
                        op(
                            ctx,
                            HirOp::SetProp {
                                key: name.clone(),
                                span,
                            },
                        );
                    }
                    ClassMemberKey::Computed(key_expr) => {
                        // SetPropDyn needs [obj, key, value] with value on top.
                        let obj_slot = alloc_slot(ctx);
                        if member.is_static {
                            op(
                                ctx,
                                HirOp::LoadLocal {
                                    id: ctor_slot,
                                    span,
                                },
                            );
                        } else {
                            op(
                                ctx,
                                HirOp::LoadLocal {
                                    id: proto_slot,
                                    span,
                                },
                            );
                        }
                        op(ctx, HirOp::StoreLocal { id: obj_slot, span });
                        let key_slot = alloc_slot(ctx);
                        compile_expression(key_expr, ctx)?;
                        op(ctx, HirOp::StoreLocal { id: key_slot, span });
                        op(ctx, HirOp::LoadLocal { id: obj_slot, span });
                        op(ctx, HirOp::LoadLocal { id: key_slot, span });
                        op(
                            ctx,
                            HirOp::LoadLocal {
                                id: method_slot,
                                span,
                            },
                        );
                        op(ctx, HirOp::SetPropDyn { span });
                    }
                }
                op(ctx, HirOp::Pop { span });
            }
            ClassMemberKind::Get(fe) | ClassMemberKind::Set(fe) => {
                let is_getter = matches!(&member.kind, ClassMemberKind::Get(_));
                ctx.next_static_home = member.is_static;
                compile_function_expr(fe, ctx)?;
                let accessor_slot = alloc_slot(ctx);
                op(
                    ctx,
                    HirOp::StoreLocal {
                        id: accessor_slot,
                        span,
                    },
                );

                // Build descriptor object: { get/set: fn, configurable: true }
                op(ctx, HirOp::NewObject { span });
                let desc_slot = alloc_slot(ctx);
                op(
                    ctx,
                    HirOp::StoreLocal {
                        id: desc_slot,
                        span,
                    },
                );

                // desc.get/set = accessor: SetProp needs [value, obj] with obj on top.
                let accessor_prop = if is_getter { "get" } else { "set" };
                op(
                    ctx,
                    HirOp::LoadLocal {
                        id: accessor_slot,
                        span,
                    },
                ); // value
                op(
                    ctx,
                    HirOp::LoadLocal {
                        id: desc_slot,
                        span,
                    },
                ); // obj on top
                op(
                    ctx,
                    HirOp::SetProp {
                        key: accessor_prop.to_string(),
                        span,
                    },
                );
                op(ctx, HirOp::Pop { span });

                // desc.configurable = true: SetProp needs [value, obj] with obj on top.
                op(
                    ctx,
                    HirOp::LoadConst {
                        value: HirConst::Bool(true),
                        span,
                    },
                ); // value
                op(
                    ctx,
                    HirOp::LoadLocal {
                        id: desc_slot,
                        span,
                    },
                ); // obj on top
                op(
                    ctx,
                    HirOp::SetProp {
                        key: "configurable".to_string(),
                        span,
                    },
                );
                op(ctx, HirOp::Pop { span });

                // Object.defineProperty(target, key, desc)
                // CallBuiltin(defineProperty, 3): args[0]=target, args[1]=key, args[2]=desc
                if member.is_static {
                    op(
                        ctx,
                        HirOp::LoadLocal {
                            id: ctor_slot,
                            span,
                        },
                    ); // arg0: target
                } else {
                    op(
                        ctx,
                        HirOp::LoadLocal {
                            id: proto_slot,
                            span,
                        },
                    ); // arg0: target
                }
                match &member.key {
                    ClassMemberKey::Ident(name) | ClassMemberKey::PrivateIdent(name) => {
                        op(
                            ctx,
                            HirOp::LoadConst {
                                value: HirConst::String(name.clone()),
                                span,
                            },
                        );
                    }
                    ClassMemberKey::Computed(key_expr) => {
                        compile_expression(key_expr, ctx)?;
                    }
                }
                op(
                    ctx,
                    HirOp::LoadLocal {
                        id: desc_slot,
                        span,
                    },
                ); // arg2: desc
                op(
                    ctx,
                    HirOp::CallBuiltin {
                        builtin: b("Object", "defineProperty"),
                        argc: 3,
                        span,
                    },
                );
                op(ctx, HirOp::Pop { span });
            }
            ClassMemberKind::Field(init_expr) => {
                if member.is_static {
                    // SetProp needs [value, obj] with obj on top.
                    match &member.key {
                        ClassMemberKey::Ident(name) | ClassMemberKey::PrivateIdent(name) => {
                            if let Some(init) = init_expr {
                                compile_static_initializer(init, ctor_slot, ctx)?;
                            } else {
                                op(
                                    ctx,
                                    HirOp::LoadConst {
                                        value: HirConst::Undefined,
                                        span,
                                    },
                                );
                            }
                            op(
                                ctx,
                                HirOp::LoadLocal {
                                    id: ctor_slot,
                                    span,
                                },
                            ); // obj on top
                            op(ctx, HirOp::DefineNext { span });
                            op(
                                ctx,
                                HirOp::SetProp {
                                    key: name.clone(),
                                    span,
                                },
                            );
                        }
                        ClassMemberKey::Computed(key_expr) => {
                            // SetPropDyn needs [obj, key, value] with value on top.
                            let value_slot = alloc_slot(ctx);
                            if let Some(init) = init_expr {
                                compile_static_initializer(init, ctor_slot, ctx)?;
                            } else {
                                op(
                                    ctx,
                                    HirOp::LoadConst {
                                        value: HirConst::Undefined,
                                        span,
                                    },
                                );
                            }
                            op(
                                ctx,
                                HirOp::StoreLocal {
                                    id: value_slot,
                                    span,
                                },
                            );
                            let key_slot = alloc_slot(ctx);
                            compile_expression(key_expr, ctx)?;
                            op(ctx, HirOp::StoreLocal { id: key_slot, span });
                            op(
                                ctx,
                                HirOp::LoadLocal {
                                    id: ctor_slot,
                                    span,
                                },
                            );
                            op(ctx, HirOp::LoadLocal { id: key_slot, span });
                            op(
                                ctx,
                                HirOp::LoadLocal {
                                    id: value_slot,
                                    span,
                                },
                            );
                            op(ctx, HirOp::SetPropDyn { span });
                        }
                    }
                    op(ctx, HirOp::Pop { span });
                }
                // Instance fields are handled in the constructor body.
            }
        }
    }

    // Class methods (static ones too) and `constructor` are not enumerable.
    // A class's static fields stay enumerable, so only its static methods are named.
    op(ctx, HirOp::LoadLocal { id: proto_slot, span });
    op(ctx, HirOp::CallBuiltin { builtin: b("Object", "hideMethods"), argc: 1, span });
    op(ctx, HirOp::Pop { span });
    let mut static_methods: Vec<String> = vec!["prototype".to_string()];
    static_methods.extend(ce
        .body
        .members
        .iter()
        .filter_map(|m| match (&m.key, &m.kind) {
            (ClassMemberKey::Ident(name), ClassMemberKind::Method(_)) if m.is_static => Some(name.clone()),
            _ => None,
        })
        .collect::<Vec<String>>());
    op(ctx, HirOp::LoadLocal { id: ctor_slot, span });
    for name in &static_methods {
        op(ctx, HirOp::LoadConst { value: HirConst::String(name.clone()), span });
    }
    op(ctx, HirOp::CallBuiltin { builtin: b("Object", "hideMethods"), argc: 1 + static_methods.len() as u32, span });
    op(ctx, HirOp::Pop { span });

    if super_scope {
        ctx.locals.pop_scope();
    }
    ctx.super_name = outer_super_name;
    if self_slot.is_some() {
        ctx.locals.pop_scope();
    }
    // The original ctor_fn is still on the stack as the class expression result.
    Ok(())
}


/// Marks the block that carries a constructor's instance fields to its `super(...)`.
const FIELD_INITS: NodeId = NodeId(u32::MAX - 1);

/// Instance fields (`x = 1;`, `#y;`) become assignments to `this` at the
/// start of the constructor, or right after `super(...)` in a subclass.
fn with_instance_fields(mut ctor: FunctionExprData, ce: &ClassExprData, span: Span) -> FunctionExprData {
    // The constructor's source text is the whole class.
    ctor.span = span;
    if !ce.body.members.iter().any(|m| !m.is_static && matches!(m.kind, ClassMemberKind::Field(_))) {
        return ctor;
    }
    // Instance field initializers may hold arrows, which need this constructor's `this`.
    ctor.contains_arrow = true;
    let synthetic = NodeId(u32::MAX);
    let assignments: Vec<Statement> = ce
        .body
        .members
        .iter()
        .filter(|m| !m.is_static)
        .filter_map(|m| {
            let ClassMemberKind::Field(init) = &m.kind else { return None };
            let property = match &m.key {
                ClassMemberKey::Ident(name) | ClassMemberKey::PrivateIdent(name) => MemberProperty::Identifier(name.clone()),
                ClassMemberKey::Computed(key) => MemberProperty::Expression(key.clone()),
            };
            let mut value = init.clone().unwrap_or_else(|| {
                Box::new(Expression::Identifier(IdentifierExpr { id: synthetic, span, name: "undefined".to_string() }))
            });
            if let ClassMemberKey::Ident(name) | ClassMemberKey::PrivateIdent(name) = &m.key {
                crate::frontend::ast::name_anonymous_function(&mut value, name.strip_prefix("__liora_").filter(|own| own.starts_with('#')).unwrap_or(name));
            }
            Some(Statement::Expression(ExpressionStmt {
                id: synthetic,
                span,
                expression: Box::new(Expression::Assign(AssignExpr {
                    id: synthetic,
                    span,
                    left: Box::new(Expression::Member(MemberExpr {
                        id: synthetic,
                        span,
                        object: Box::new(Expression::This(ThisExpr { id: synthetic, span })),
                        property,
                        optional: false,
                    })),
                    right: value,
                })),
            }))
        })
        .collect();
    if assignments.is_empty() {
        return ctor;
    }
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
            Some(at) => {
                block.body.splice(at..at, assignments);
            }
            // Lowering puts them where the call is.
            None => block.body.insert(0, Statement::Block(BlockStmt { id: FIELD_INITS, span, body: assignments })),
        }
    }
    ctor
}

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
                            id: inner_id,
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
        }
    } else {
        FunctionExprData {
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
        ObjectPropertyKey::Computed(key) => compile_expression(key, ctx)?,
    }
    op(ctx, HirOp::NewObject { span });
    // SetProp takes [value, object] with the object on top and leaves the value.
    op(ctx, HirOp::Dup { span });
    compile_expression(&property.value, ctx)?;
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
            Some(ctx.super_name.clone()),
        )?;
        let nested_captures: Vec<String> = hir
            .captured_names
            .iter()
            .filter(|n| !ctx.locals.contains_key(*n))
            .cloned()
            .collect();
        taken_funcs[own] = hir.seal();
        let computed_idx = own_index;
        ctx.functions = Some(taken_funcs);
        for cap in nested_captures {
            get_or_alloc_capture_slot(ctx, &cap);
        }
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
        return_slot: None,
        exception_regions: Vec::new(),
        current_loop_label: None,
        label_map: HashMap::default(),
        allow_function_captures: true,
        captured_names: Vec::new(),
        outer_binding_names: outer_binding_names.unwrap_or_default(),
        with_binding_names: outer_with_binding_names.unwrap_or_default(),
        inherited_with_slot_count: 0,
        strict: function_is_strict,
        super_name: super_name.clone().unwrap_or_else(|| SUPER_NAME.to_string()),
        scalars: HashMap::default(),
    };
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
    }
    bind_this_for_arrows(&mut ctx, span, fe.contains_arrow);
    bind_new_target_for_arrows(&mut ctx, span, fe.contains_arrow);
    let mut hoisted_var_names = NameList::default();
    collect_hoisted_var_names_from_statement(&fe.body, &mut hoisted_var_names);
    for hoisted_var_name in hoisted_var_names.names {
        ctx.locals.slot_or_next(&hoisted_var_name, &mut ctx.next_slot);
    }
    for with_binding_name in ctx.with_binding_names.clone() {
        if let Some(slot) = get_or_alloc_capture_slot(&mut ctx, &with_binding_name) {
            ctx.with_object_slots.push(slot);
        }
    }
    ctx.inherited_with_slot_count = ctx.with_object_slots.len();
    // A named function expression sees itself under its name, unless a
    // parameter or variable of that name shadows it.
    if let (Some(name), false, Some(_)) = (fe.name.as_ref(), fe.inferred_name, self_index)
        && !ctx.locals.contains_key(name)
    {
        let slot = ctx.next_slot;
        ctx.next_slot += 1;
        ctx.locals.insert(name.clone(), slot);
        ctx.self_name = Some((name.clone(), slot));
        ctx.blocks[ctx.current_block].ops.push(HirOp::LoadCallee { span });
        ctx.blocks[ctx.current_block].ops.push(HirOp::StoreLocal { id: slot, span });
    }
    emit_param_preamble(&fe.params, &param_names, &pattern_params, span, &mut ctx)?;
    if fe.is_generator && !has_simple_parameter_list {
        ctx.blocks[ctx.current_block].ops.push(HirOp::MakeGenerator { span });
    }
    ctx.async_generator = fe.is_async && fe.is_generator;
    ctx.static_home = static_home;
    ctx.function_body = true;
    let _ = compile_statement(&fe.body, &mut ctx)?;
    ctx.blocks[ctx.current_block].terminator = terminator_for_exit(&ctx);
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
    if has_parent { format!("{SUPER_NAME}_class{}", class.0) } else { NO_PARENT_NAME.to_string() }
}

/// The name an object literal is bound under while its methods use `super`.
fn home_object_name(literal: NodeId) -> String {
    format!("{HOME_OBJECT_PREFIX}{}", literal.0)
}

/// `super_name` in a class without `extends`.
const NO_PARENT_NAME: &str = "__super__none";

const SUPER_NAME: &str = "__super__";
const ARROW_THIS_NAME: &str = "%this";
/// A static field's initializer: `this` is the class, which lives in `ctor_slot`.
/// The initializer is compiled like an arrow that reads `this` from that slot.
fn compile_static_initializer(init: &Expression, ctor_slot: u32, ctx: &mut LowerCtx<'_>) -> Result<(), LowerError> {
    let was_arrow = std::mem::replace(&mut ctx.is_arrow, true);
    let was_strict = std::mem::replace(&mut ctx.strict, true);
    let was_static = std::mem::replace(&mut ctx.static_home, true);
    ctx.locals.push_scope();
    ctx.locals.bind_scoped(ARROW_THIS_NAME, ctor_slot);
    let result = compile_expression(init, ctx);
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
    if ctx.is_arrow {
        return;
    }
    if let Some(&slot) = ctx.locals.get(ARROW_THIS_NAME) {
        op(ctx, HirOp::LoadThis { span });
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
/// Gives a non-arrow function a `%this` binding holding its `this`, so the
/// arrow functions inside it see that same `this` (arrows have none of their own).
fn bind_this_for_arrows(ctx: &mut LowerCtx<'_>, span: Span, contains_arrow: bool) {
    if ctx.is_arrow || !contains_arrow {
        return;
    }
    let slot = ctx.next_slot;
    ctx.next_slot += 1;
    ctx.locals.insert(ARROW_THIS_NAME.to_string(), slot);
    op(ctx, HirOp::LoadThis { span });
    op(ctx, HirOp::StoreLocal { id: slot, span });
}

fn compile_arrow_inline(af: &ArrowFunctionExpr, ctx: &mut LowerCtx<'_>) -> Result<(), LowerError> {
    let span = af.span;
    ctx.next_is_arrow = true;
    let as_fe = FunctionExprData {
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

/// The builtin tried first for a method call with that name and number of arguments. The receiver's
/// own method, when it is another one, gets the same arguments (see `own_method_for_shortcut`).
fn method_shortcut(name: &str, given: usize) -> Option<(&'static str, &'static str)> {
    let (category, name, most) = match name {
        "set" if given == 2 => ("Map", "set", 2),
        "get" if given == 1 => ("Map", "get", 1),
        "has" if given == 1 => ("Collection", "has", 1),
        "add" if given == 1 => ("Set", "add", 1),
        "getTime" => ("Date", "getTime", 0),
        "toString" => ("Date", "toString", 0),
        "toISOString" => ("Date", "toISOString", 0),
        "slice" => ("Array", "slice", 2),
        "concat" => ("Array", "concat", usize::MAX),
        "indexOf" => ("Array", "indexOf", 2),
        "includes" => ("Array", "includes", 2),
        "join" => ("Array", "join", 1),
        "shift" => ("Array", "shift", 0),
        "unshift" => ("Array", "unshift", usize::MAX),
        "reverse" => ("Array", "reverse", 0),
        "fill" => ("Array", "fill", 3),
        "split" => ("String", "split", 2),
        "trim" => ("String", "trim", 0),
        "toLowerCase" => ("String", "toLowerCase", 0),
        "toUpperCase" => ("String", "toUpperCase", 0),
        "charAt" => ("String", "charAt", 1),
        "repeat" => ("String", "repeat", 1),
        "hasOwnProperty" if given == 1 => ("Object", "hasOwnProperty", 1),
        "propertyIsEnumerable" if given == 1 => ("Object", "propertyIsEnumerable", 1),
        _ => return None,
    };
    (given <= most).then_some((category, name))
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
                MemberProperty::Identifier(name) => {
                    op(ctx, HirOp::LoadLocal { id: object, span: e.span });
                    op(ctx, HirOp::GetProp { key: name.clone(), span: e.span });
                }
                MemberProperty::Expression(name) => {
                    compile_expression(name, ctx)?;
                    op(ctx, HirOp::StoreLocal { id: key, span: e.span });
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
        (None, Expression::Member(m)) => emit_super_store(m, result_slot, ctx, e.span)?,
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
    use crate::frontend::ast::{ArrayPatternElem, ObjectPatternProp, ObjectPatternTarget};
    match expr {
        Expression::ObjectLiteral(obj) => {
            let mut props = Vec::new();
            for po in &obj.properties {
                let ObjectPropertyOrSpread::Property(p) = po else {
                    if let ObjectPropertyOrSpread::Spread(Expression::Identifier(ident)) = po {
                        props.push(ObjectPatternProp {
                            key: String::new(),
                            computed: None,
                            target: ObjectPatternTarget::Ident(ident.name.clone()),
                            shorthand: false,
                            default_init: None,
                            rest: true,
                        });
                        continue;
                    }
                    return None;
                };
                if p.kind != ObjectPropertyKind::Data {
                    return None;
                }
                let key_str = match &p.key {
                    ObjectPropertyKey::Static(s) => s.clone(),
                    ObjectPropertyKey::Computed(_) => return None,
                };
                let (value, default_init) = expr_to_binding_element(&p.value)?;
                let (target, shorthand) = match value {
                    Binding::Ident(name) => {
                        let shorthand = key_str == name;
                        (ObjectPatternTarget::Ident(name), shorthand)
                    }
                    pattern => (ObjectPatternTarget::Pattern(Box::new(pattern)), false),
                };
                props.push(ObjectPatternProp {
                    key: key_str,
                    computed: None,
                    target,
                    shorthand,
                    default_init,
                    rest: false,
                });
            }
            Some(Binding::ObjectPattern(props))
        }
        Expression::ArrayLiteral(arr) => {
            let mut elems = Vec::new();
            for el in &arr.elements {
                match el {
                    ArrayElement::Expr(expr) => {
                        let (binding, default_init) = expr_to_binding_element(expr)?;
                        elems.push(ArrayPatternElem {
                            binding: Some(binding),
                            default_init,
                            rest: false,
                        });
                    }
                    ArrayElement::Hole => {
                        elems.push(ArrayPatternElem {
                            binding: None,
                            default_init: None,
                            rest: false,
                        });
                    }
                    ArrayElement::Spread(expr) => {
                        let binding = expr_target_to_binding(expr)?;
                        elems.push(ArrayPatternElem {
                            binding: Some(binding),
                            default_init: None,
                            rest: true,
                        });
                    }
                }
            }
            Some(Binding::ArrayPattern(elems))
        }
        _ => None,
    }
}

/// An assignment target: an identifier or a nested literal pattern.
fn expr_target_to_binding(expr: &Expression) -> Option<Binding> {
    match expr {
        Expression::Identifier(id) => Some(Binding::Ident(id.name.clone())),
        Expression::ObjectLiteral(_) | Expression::ArrayLiteral(_) => {
            expr_to_binding_for_assign(expr)
        }
        Expression::Member(_) => Some(Binding::Target(Box::new(expr.clone()))),
        _ => None,
    }
}

/// One pattern element: a target, optionally with `= default`. The default is
/// named after the target when the target is a plain identifier.
fn expr_to_binding_element(expr: &Expression) -> Option<(Binding, Option<Box<Expression>>)> {
    match expr {
        Expression::Assign(assign) => {
            let binding = expr_target_to_binding(&assign.left)?;
            let mut default_init = (*assign.right).clone();
            if let Binding::Ident(name) = &binding {
                crate::frontend::ast::name_anonymous_function(&mut default_init, name);
            }
            Some((binding, Some(Box::new(default_init))))
        }
        other => Some((expr_target_to_binding(other)?, None)),
    }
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

/// Whether `compile_identifier_default` would have to look `e` up on the
/// global object at run time (or give up): no local, capture, builtin or
/// function of that name.
fn identifier_is_unbound(e: &IdentifierExpr, ctx: &mut LowerCtx<'_>) -> bool {
    e.name != "undefined"
        && !ctx.locals.contains_key(&e.name)
        && !GLOBAL_NAMES.contains(&e.name.as_str())
        && !(ctx.allow_function_captures
            && ctx
                .outer_binding_names.contains(&e.name))
        && !get_func_index(ctx).contains_key(&e.name)
}

/// `++t` as `t = t - -1`, so captures, globals and properties are read and
/// written the way assignment does it, and `t` is made a number on the way
/// (`"1" - -1` is 2). Postfix gives back the number before the update.
fn compile_update_as_assignment(
    p: &crate::frontend::ast::PostfixExpr,
    inc: bool,
    prefix: bool,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    use crate::frontend::ast::{BinaryExpr, LiteralExpr, LiteralValue};
    let int = |value: i64| {
        Expression::Literal(LiteralExpr {
            id: p.id,
            span: p.span,
            value: LiteralValue::Int(value),
            legacy_octal: false,
        })
    };
    let binary = |op: BinaryOp, left: Expression, right: Expression| {
        Expression::Binary(BinaryExpr {
            id: p.id,
            span: p.span,
            op,
            left: Box::new(left),
            right: Box::new(right),
        })
    };
    let step = if inc { -1 } else { 1 };
    let updated = binary(BinaryOp::Sub, crate::frontend::parser::held_by(&p.argument, p.id), int(step));
    let assign = Expression::Assign(AssignExpr {
        id: p.id,
        span: p.span,
        left: p.argument.clone(),
        right: Box::new(updated),
    });
    let expression = if prefix {
        assign
    } else {
        binary(BinaryOp::Add, assign, int(step))
    };
    compile_expression(&expression, ctx)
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
        op(
            ctx,
            HirOp::LoadLocal {
                id: slot,
                span: e.span,
            },
        );
    } else if ctx.allow_function_captures && ctx.outer_binding_names.contains(&e.name) {
        // An enclosing function's binding wins over the built-in names list.
        if let Some(slot) = get_or_alloc_capture_slot(ctx, &e.name) {
            compile_load_captured(slot, e.span, ctx);
        } else {
            return Err(LowerError::Unsupported(
                format!("undefined variable '{}'", e.name),
                Some(e.span),
            ));
        }
    } else if GLOBAL_NAMES.contains(&e.name.as_str()) {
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
        op(ctx, HirOp::LoadConst { value: HirConst::Global("globalThis".to_string()), span });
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
    } else if GLOBAL_NAMES.contains(&e.name.as_str()) {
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
        && ctx.locals.contains_key(&e.name)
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
        set_term(
            ctx,
            HirTerminator::Branch {
                cond: still_exists_slot,
                then_block: read_block,
                else_block: miss_block,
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

    compile_identifier_without_capture_alloc(e, ctx)?;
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
    if let Some(&slot) = ctx.locals.get(&id.name) {
        op(
            ctx,
            HirOp::LoadLocal {
                id: value_slot,
                span,
            },
        );
        op(ctx, HirOp::StoreLocal { id: slot, span });
    } else if GLOBAL_NAMES.contains(&id.name.as_str()) {
        op(
            ctx,
            HirOp::LoadConst {
                value: HirConst::Global("globalThis".to_string()),
                span,
            },
        );
        op(
            ctx,
            HirOp::LoadLocal {
                id: value_slot,
                span,
            },
        );
        op(ctx, HirOp::Swap { span });
        op(
            ctx,
            HirOp::SetProp {
                key: id.name.clone(),
                span,
            },
        );
        op(ctx, HirOp::Pop { span });
    } else if ctx.allow_function_captures
        && ctx
            .outer_binding_names.contains(&id.name)
    {
        if let Some(slot) = get_or_alloc_capture_slot(ctx, &id.name) {
            op(
                ctx,
                HirOp::LoadLocal {
                    id: value_slot,
                    span,
                },
            );
            op(ctx, HirOp::StoreLocal { id: slot, span });
            return Ok(());
        }
        // Not capturable here (top-level code): the store goes to the global.
        return store_undeclared_from_slot(id, value_slot, span, ctx);
    } else if ctx.allow_function_captures && !(ctx.strict && !GLOBAL_NAMES.contains(&id.name.as_str())) {
        op(
            ctx,
            HirOp::LoadConst {
                value: HirConst::Global("globalThis".to_string()),
                span,
            },
        );
        op(
            ctx,
            HirOp::LoadLocal {
                id: value_slot,
                span,
            },
        );
        op(ctx, HirOp::Swap { span });
        op(
            ctx,
            HirOp::SetProp {
                key: id.name.clone(),
                span,
            },
        );
        op(ctx, HirOp::Pop { span });
    } else {
        return store_undeclared_from_slot(id, value_slot, span, ctx);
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
        op(
            ctx,
            HirOp::LoadLocal {
                id: value_slot,
                span,
            },
        );
        op(ctx, HirOp::StoreLocal { id: slot, span });
        return Ok(());
    }

    if ctx.strict && !GLOBAL_NAMES.contains(&id.name.as_str()) {
        return store_undeclared_from_slot(id, value_slot, span, ctx);
    }
    if GLOBAL_NAMES.contains(&id.name.as_str()) || ctx.allow_function_captures {
        op(
            ctx,
            HirOp::LoadConst {
                value: HirConst::Global("globalThis".to_string()),
                span,
            },
        );
        op(
            ctx,
            HirOp::LoadLocal {
                id: value_slot,
                span,
            },
        );
        op(ctx, HirOp::Swap { span });
        op(
            ctx,
            HirOp::SetProp {
                key: id.name.clone(),
                span,
            },
        );
        op(ctx, HirOp::Pop { span });
        return Ok(());
    }

    store_undeclared_from_slot(id, value_slot, span, ctx)
}

/// Assigns to a name no scope declares: sloppy code creates a global
/// property; strict code throws a ReferenceError when the store runs.
fn store_undeclared_from_slot(
    id: &IdentifierExpr,
    value_slot: u32,
    span: Span,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    if ctx.strict {
        // A global that exists is set; otherwise the store throws.
        let cond_slot = alloc_slot(ctx);
        op(ctx, HirOp::LoadConst { value: HirConst::String(id.name.clone()), span });
        op(ctx, HirOp::LoadConst { value: HirConst::Global("globalThis".to_string()), span });
        op(ctx, HirOp::In { span });
        op(ctx, HirOp::StoreLocal { id: cond_slot, span });
        let found_block = new_block(ctx, span);
        let miss_block = new_block(ctx, span);
        let merge_block = new_block(ctx, span);
        set_term(ctx, HirTerminator::Branch { cond: cond_slot, then_block: found_block, else_block: miss_block });

        ctx.current_block = found_block as usize;
        op(ctx, HirOp::LoadConst { value: HirConst::Global("globalThis".to_string()), span });
        op(ctx, HirOp::LoadLocal { id: value_slot, span });
        op(ctx, HirOp::Swap { span });
        op(ctx, HirOp::SetProp { key: id.name.clone(), span });
        op(ctx, HirOp::Pop { span });
        set_term(ctx, HirTerminator::Jump { target: merge_block });

        ctx.current_block = miss_block as usize;
        op(ctx, HirOp::LoadConst { value: HirConst::String(format!("{} is not defined", id.name)), span });
        op(ctx, HirOp::CallBuiltin { builtin: b("Error", "ReferenceError"), argc: 1, span });
        set_term(ctx, HirTerminator::Throw { span });

        ctx.current_block = merge_block as usize;
        return Ok(());
    }
    op(
        ctx,
        HirOp::LoadConst {
            value: HirConst::Global("globalThis".to_string()),
            span,
        },
    );
    op(ctx, HirOp::LoadLocal { id: value_slot, span });
    op(ctx, HirOp::Swap { span });
    op(ctx, HirOp::SetProp { key: id.name.clone(), span });
    op(ctx, HirOp::Pop { span });
    Ok(())
}

fn compile_identifier_assignment_with(
    assign_expr: &AssignExpr,
    id: &IdentifierExpr,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    compile_expression(&assign_expr.right, ctx)?;
    let value_slot = alloc_slot(ctx);
    op(
        ctx,
        HirOp::StoreLocal {
            id: value_slot,
            span: assign_expr.span,
        },
    );

    let merge_block = new_block(ctx, assign_expr.span);
    let descriptor_slot = alloc_slot(ctx);
    let proxy_post_write_slot = alloc_slot(ctx);
    let likely_compound_assignment = matches!(
        assign_expr.right.as_ref(),
        Expression::Binary(binary_expression)
            if matches!(
                binary_expression.left.as_ref(),
                Expression::Identifier(left_identifier) if left_identifier.name == id.name
            )
    );
    let with_slots = ctx.with_object_slots.clone();
    for with_slot in with_slots.iter().rev() {
        let cond_slot = if likely_compound_assignment {
            emit_with_has_property_check(*with_slot, &id.name, assign_expr.span, ctx)
        } else {
            emit_with_has_binding_check(*with_slot, &id.name, assign_expr.span, ctx)
        };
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
        if !likely_compound_assignment {
            let still_exists_slot =
                emit_with_has_property_check(*with_slot, &id.name, assign_expr.span, ctx);
            let write_block = new_block(ctx, assign_expr.span);
            set_term(
                ctx,
                HirTerminator::Branch {
                    cond: still_exists_slot,
                    then_block: write_block,
                    else_block: miss_block,
                },
            );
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

fn compile_identifier_call_with(
    call_expr: &CallExpr,
    id: &IdentifierExpr,
    ctx: &mut LowerCtx<'_>,
) -> Result<(), LowerError> {
    let receiver_slot = alloc_slot(ctx);
    let callee_slot = alloc_slot(ctx);
    let merge_block = new_block(ctx, call_expr.span);
    let with_slots = ctx.with_object_slots.clone();

    for with_slot in with_slots.iter().rev() {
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
        op(
            ctx,
            HirOp::LoadLocal {
                id: *with_slot,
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

    let fallback_receiver = HirConst::Global("globalThis".to_string());
    op(
        ctx,
        HirOp::LoadConst {
            value: fallback_receiver,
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

    op(
        ctx,
        HirOp::LoadConst {
            value: HirConst::Bool(true),
            span,
        },
    );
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
                    MemberProperty::Identifier(name) => format!("{object}.{name}"),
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
                    value: HirConst::String(pattern.clone()),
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
            let lexical = ctx.is_arrow
                && (ctx.locals.contains_key(ARROW_THIS_NAME)
                    || ctx.outer_binding_names.contains(ARROW_THIS_NAME));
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
            if ctx.with_object_slots.is_empty() {
                compile_identifier_default(e, ctx)?;
            } else {
                compile_identifier_with(e, ctx)?;
            }
        }
        Expression::Binary(e) => match e.op {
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
                        if ctx.with_object_slots.is_empty() && identifier_is_unbound(id, ctx) =>
                    {
                        compile_load_global_identifier(&id.name, id.span, false, ctx);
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
                    && !ctx.with_object_slots.is_empty()
                {
                    compile_identifier_delete_with(id, e.span, ctx);
                } else if let Expression::Member(m) = e.argument.as_ref() {
                    compile_expression(&m.object, ctx)?;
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
                    let Some(&slot) = ctx.locals.get(&id.name) else {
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
                    let Some(&slot) = ctx.locals.get(&id.name) else {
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
                if ctx.with_object_slots.is_empty() {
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
                compile_expression(&e.right, ctx)?;
                let value_slot = alloc_slot(ctx);
                op(ctx, HirOp::StoreLocal { id: value_slot, span: e.span });
                emit_super_store(m, value_slot, ctx, e.span)?;
                op(ctx, HirOp::LoadLocal { id: value_slot, span: e.span });
            }
            Expression::Member(m) if scalar_slot(m, ctx).is_some() => {
                let slot = scalar_slot(m, ctx).unwrap_or_default();
                if matches!(e.right.as_ref(), Expression::Binary(binary) if matches!(binary.left.as_ref(), Expression::Target(_))) {
                    ctx.target = Some(AssignTarget::Local(slot));
                }
                compile_expression(&e.right, ctx)?;
                op(ctx, HirOp::Dup { span: e.span });
                op(ctx, HirOp::StoreLocal { id: slot, span: e.span });
            }
            Expression::Member(m) => {
                compile_expression(&m.object, ctx)?;
                let compound = matches!(e.right.as_ref(), Expression::Binary(binary) if matches!(binary.left.as_ref(), Expression::Target(_)));
                match &m.property {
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
                        compile_expression(key_expr, ctx)?;
                        op(
                            ctx,
                            HirOp::StoreLocal {
                                id: key_slot,
                                span: e.span,
                            },
                        );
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
                    let (obj_name, prop) = match (&m.object.as_ref(), &m.property) {
                        (Expression::Identifier(obj), MemberProperty::Identifier(p)) => {
                            (Some(&obj.name), p.as_str())
                        }
                        (_, MemberProperty::Identifier(p)) => (None, p.as_str()),
                        _ => (None, ""),
                    };
                    if args_has_spread(&e.args) {
                        compile_member_call_with_spread(m, &e.args, chain_end, ctx, e.span)?;
                    } else if matches!(obj_name, Some(s) if s == "console") && prop == "log" {
                        for arg in &e.args {
                            compile_call_arg(arg, ctx, e.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Host", "print"),
                            argc: e.args.len() as u32,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Math")
                        && prop == "floor"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Math", "floor"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Math")
                        && prop == "abs"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Math", "abs"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Math") && prop == "min" {
                        for arg in &e.args {
                            compile_call_arg(arg, ctx, e.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Math", "min"),
                            argc: e.args.len() as u32,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Math") && prop == "max" {
                        for arg in &e.args {
                            compile_call_arg(arg, ctx, e.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Math", "max"),
                            argc: e.args.len() as u32,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Math")
                        && prop == "pow"
                        && e.args.len() == 2
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        compile_call_arg(&e.args[1], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Math", "pow"),
                            argc: 2,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Math")
                        && prop == "ceil"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Math", "ceil"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Math")
                        && prop == "round"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Math", "round"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Math")
                        && prop == "sqrt"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Math", "sqrt"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Math")
                        && prop == "sign"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Math", "sign"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Math")
                        && prop == "trunc"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Math", "trunc"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Math") && prop == "sumPrecise" {
                        for arg in &e.args {
                            compile_call_arg(arg, ctx, e.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Math", "sumPrecise"),
                            argc: e.args.len() as u32,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Math")
                        && prop == "random"
                        && e.args.is_empty()
                    {
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Math", "random"),
                            argc: 0,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "JSON")
                        && prop == "parse"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Json", "parse"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "JSON")
                        && prop == "stringify"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Json", "stringify"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Object")
                        && prop == "create"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Object", "create"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Object")
                        && prop == "keys"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Object", "keys"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Object")
                        && prop == "values"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Object", "values"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Object")
                        && prop == "entries"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Object", "entries"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Object")
                        && prop == "assign"
                        && !e.args.is_empty()
                    {
                        for arg in &e.args {
                            compile_call_arg(arg, ctx, e.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Object", "assign"),
                            argc: e.args.len() as u32,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Object")
                        && prop == "preventExtensions"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Object", "preventExtensions"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Object")
                        && prop == "seal"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Object", "seal"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Object")
                        && prop == "setPrototypeOf"
                        && e.args.len() == 2
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        compile_call_arg(&e.args[1], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Object", "setPrototypeOf"),
                            argc: 2,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Object")
                        && prop == "propertyIsEnumerable"
                        && e.args.len() == 2
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        compile_call_arg(&e.args[1], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Object", "propertyIsEnumerable"),
                            argc: 2,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Object")
                        && prop == "getPrototypeOf"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Object", "getPrototypeOf"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Object")
                        && prop == "freeze"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Object", "freeze"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Object")
                        && prop == "isExtensible"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Object", "isExtensible"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Object")
                        && prop == "isFrozen"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Object", "isFrozen"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Object")
                        && prop == "isSealed"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Object", "isSealed"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Object")
                        && prop == "hasOwn"
                        && e.args.len() == 2
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        compile_call_arg(&e.args[1], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Object", "hasOwn"),
                            argc: 2,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Object")
                        && prop == "is"
                        && e.args.len() == 2
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        compile_call_arg(&e.args[1], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Object", "is"),
                            argc: 2,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Object")
                        && prop == "fromEntries"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Object", "fromEntries"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Object")
                        && prop == "getOwnPropertyNames"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Object", "getOwnPropertyNames"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Number")
                        && prop == "isInteger"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Number", "isInteger"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Number")
                        && prop == "isSafeInteger"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Number", "isSafeInteger"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Number")
                        && prop == "isFinite"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Number", "isFinite"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Number")
                        && prop == "isNaN"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Number", "isNaN"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "String") && prop == "fromCharCode"
                    {
                        for arg in &e.args {
                            compile_call_arg(arg, ctx, e.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("String", "fromCharCode"),
                            argc: e.args.len() as u32,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Array")
                        && prop == "isArray"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Array", "isArray"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Error")
                        && prop == "isError"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Error", "isError"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "Date")
                        && prop == "now"
                        && e.args.is_empty()
                    {
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Date", "now"),
                            argc: 0,
                            span: e.span,
                        });
                    } else if matches!(obj_name, Some(s) if s == "RegExp")
                        && prop == "escape"
                        && e.args.len() == 1
                    {
                        compile_call_arg(&e.args[0], ctx, e.span)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("RegExp", "escape"),
                            argc: 1,
                            span: e.span,
                        });
                    } else if let Some((category, name)) = method_shortcut(prop, e.args.len()) {
                        compile_chain_object(&m.object, m.optional, chain_end, ctx)?;
                        for arg in &e.args {
                            compile_call_arg(arg, ctx, e.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b(category, name),
                            argc: (1 + e.args.len()) as u32,
                            span: e.span,
                        });
                    } else if args_has_spread(&e.args) {
                        compile_member_call_with_spread(m, &e.args, chain_end, ctx, e.span)?;
                    } else {
                        compile_chain_object(&m.object, m.optional, chain_end, ctx)?;
                        ctx.blocks[ctx.current_block]
                            .ops
                            .push(HirOp::Dup { span: e.span });
                        ctx.blocks[ctx.current_block].ops.push(HirOp::GetProp {
                            key: prop.to_string(),
                            span: e.span,
                        });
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
                if !ctx.with_object_slots.is_empty() && !args_has_spread(&e.args) =>
            {
                compile_identifier_call_with(e, id, ctx)?;
            }
            Expression::Identifier(_) if args_has_spread(&e.args) => {
                compile_call_with_spread(e.callee.as_ref(), None, &e.args, chain_end, ctx, e.span)?;
            }
            Expression::Identifier(id) if id.name == "String" => {
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                    builtin: b("Type", "String"),
                    argc: e.args.len() as u32,
                    span: e.span,
                });
            }
            Expression::Identifier(id) if id.name == "Error" => {
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                    builtin: b("Type", "Error"),
                    argc: e.args.len() as u32,
                    span: e.span,
                });
            }
            Expression::Identifier(id) if id.name == "ReferenceError" => {
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                    builtin: b("Error", "ReferenceError"),
                    argc: e.args.len() as u32,
                    span: e.span,
                });
            }
            Expression::Identifier(id) if id.name == "TypeError" => {
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                    builtin: b("Error", "TypeError"),
                    argc: e.args.len() as u32,
                    span: e.span,
                });
            }
            Expression::Identifier(id) if id.name == "RangeError" => {
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                    builtin: b("Error", "RangeError"),
                    argc: e.args.len() as u32,
                    span: e.span,
                });
            }
            Expression::Identifier(id) if id.name == "SyntaxError" => {
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                    builtin: b("Error", "SyntaxError"),
                    argc: e.args.len() as u32,
                    span: e.span,
                });
            }
            Expression::Identifier(id) if id.name == "Number" => {
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                    builtin: b("Type", "Number"),
                    argc: e.args.len() as u32,
                    span: e.span,
                });
            }
            Expression::Identifier(id) if id.name == "Boolean" => {
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                    builtin: b("Type", "Boolean"),
                    argc: e.args.len() as u32,
                    span: e.span,
                });
            }
            Expression::Identifier(id) if id.name == "Symbol" => {
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                    builtin: b("Symbol", "create"),
                    argc: e.args.len() as u32,
                    span: e.span,
                });
            }
            Expression::Identifier(id) if id.name == "print" => {
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                    builtin: b("Host", "print"),
                    argc: e.args.len() as u32,
                    span: e.span,
                });
            }
            Expression::Identifier(id) if id.name == "eval" => {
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
            Expression::Identifier(id) if id.name == "encodeURI" => {
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                    builtin: b("Global", "encodeURI"),
                    argc: e.args.len() as u32,
                    span: e.span,
                });
            }
            Expression::Identifier(id) if id.name == "__liora_template" => {
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                    builtin: b("Global", "__liora_template"),
                    argc: e.args.len() as u32,
                    span: e.span,
                });
            }
            Expression::Identifier(id) if id.name == "encodeURIComponent" => {
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                    builtin: b("Global", "encodeURIComponent"),
                    argc: e.args.len() as u32,
                    span: e.span,
                });
            }
            Expression::Identifier(id) if id.name == "decodeURI" => {
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                    builtin: b("Global", "decodeURI"),
                    argc: e.args.len() as u32,
                    span: e.span,
                });
            }
            Expression::Identifier(id) if id.name == "decodeURIComponent" => {
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                    builtin: b("Global", "decodeURIComponent"),
                    argc: e.args.len() as u32,
                    span: e.span,
                });
            }
            Expression::Identifier(id) if id.name == "escape" => {
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                    builtin: b("Global", "escape"),
                    argc: e.args.len() as u32,
                    span: e.span,
                });
            }
            Expression::Identifier(id) if id.name == "unescape" => {
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                    builtin: b("Global", "unescape"),
                    argc: e.args.len() as u32,
                    span: e.span,
                });
            }
            Expression::Identifier(id) if id.name == "RegExp" => {
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                    builtin: b("RegExp", "create"),
                    argc: e.args.len() as u32,
                    span: e.span,
                });
            }
            Expression::Identifier(id) if id.name == "parseInt" => {
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                    builtin: b("Global", "parseInt"),
                    argc: e.args.len() as u32,
                    span: e.span,
                });
            }
            Expression::Identifier(id) if id.name == "parseFloat" => {
                for arg in &e.args {
                    compile_call_arg(arg, ctx, e.span)?;
                }
                ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                    builtin: b("Global", "parseFloat"),
                    argc: e.args.len() as u32,
                    span: e.span,
                });
            }
            Expression::Identifier(id) => {
                if let Some(&slot) = ctx.locals.get(&id.name) {
                    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
                        value: HirConst::Undefined,
                        span: e.span,
                    });
                    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadLocal {
                        id: slot,
                        span: id.span,
                    });
                    for arg in &e.args {
                        compile_call_arg(arg, ctx, e.span)?;
                    }
                    ctx.blocks[ctx.current_block].ops.push(HirOp::CallMethod {
                        argc: e.args.len() as u32,
                        span: e.span,
                    });
                } else if let Some(&idx) = func_index.get(&id.name) {
                    // A direct call carries the function index in one byte.
                    if ctx.allow_function_captures || idx > u32::from(u8::MAX) {
                        ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
                            value: HirConst::Undefined,
                            span: e.span,
                        });
                        compile_expression(&Expression::Identifier(id.clone()), ctx)?;
                        for arg in &e.args {
                            compile_call_arg(arg, ctx, e.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallMethod {
                            argc: e.args.len() as u32,
                            span: e.span,
                        });
                    } else {
                        for arg in &e.args {
                            compile_call_arg(arg, ctx, e.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::Call {
                            func_index: idx,
                            argc: e.args.len() as u32,
                            span: e.span,
                        });
                    }
                } else if id.name == "Function" {
                    for arg in &e.args {
                        compile_call_arg(arg, ctx, e.span)?;
                    }
                    ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                        builtin: b("Global", "Function"),
                        argc: e.args.len() as u32,
                        span: e.span,
                    });
                } else if id.name == "isNaN" {
                    for arg in &e.args {
                        compile_call_arg(arg, ctx, e.span)?;
                    }
                    ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                        builtin: b("Global", "isNaN"),
                        argc: e.args.len() as u32,
                        span: e.span,
                    });
                } else if id.name == "isFinite" {
                    for arg in &e.args {
                        compile_call_arg(arg, ctx, e.span)?;
                    }
                    ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                        builtin: b("Global", "isFinite"),
                        argc: e.args.len() as u32,
                        span: e.span,
                    });
                } else if id.name == "parseInt" {
                    for arg in &e.args {
                        compile_call_arg(arg, ctx, e.span)?;
                    }
                    ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                        builtin: b("Global", "parseInt"),
                        argc: e.args.len() as u32,
                        span: e.span,
                    });
                } else if id.name == "parseFloat" {
                    for arg in &e.args {
                        compile_call_arg(arg, ctx, e.span)?;
                    }
                    ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                        builtin: b("Global", "parseFloat"),
                        argc: e.args.len() as u32,
                        span: e.span,
                    });
                } else if id.name == "eval" {
                    for arg in &e.args {
                        compile_call_arg(arg, ctx, e.span)?;
                    }
                    emit_eval_scope(ctx, e.span);
                    ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                        builtin: b("Global", "eval"),
                        argc: e.args.len() as u32,
                        span: e.span,
                    });
                } else if id.name == "escape" {
                    for arg in &e.args {
                        compile_call_arg(arg, ctx, e.span)?;
                    }
                    ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                        builtin: b("Global", "escape"),
                        argc: e.args.len() as u32,
                        span: e.span,
                    });
                } else if id.name == "unescape" {
                    for arg in &e.args {
                        compile_call_arg(arg, ctx, e.span)?;
                    }
                    ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                        builtin: b("Global", "unescape"),
                        argc: e.args.len() as u32,
                        span: e.span,
                    });
                } else if GLOBAL_NAMES.contains(&id.name.as_str()) {
                    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
                        value: HirConst::Global("globalThis".to_string()),
                        span: e.span,
                    });
                    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
                        value: HirConst::Global(id.name.clone()),
                        span: id.span,
                    });
                    for arg in &e.args {
                        compile_call_arg(arg, ctx, e.span)?;
                    }
                    ctx.blocks[ctx.current_block].ops.push(HirOp::CallMethod {
                        argc: e.args.len() as u32,
                        span: e.span,
                    });
                } else if ctx.allow_function_captures {
                    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
                        value: HirConst::Undefined,
                        span: e.span,
                    });
                    compile_expression(&Expression::Identifier(id.clone()), ctx)?;
                    for arg in &e.args {
                        compile_call_arg(arg, ctx, e.span)?;
                    }
                    ctx.blocks[ctx.current_block].ops.push(HirOp::CallMethod {
                        argc: e.args.len() as u32,
                        span: e.span,
                    });
                } else {
                    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
                        value: HirConst::Global("globalThis".to_string()),
                        span: e.span,
                    });
                    ctx.blocks[ctx.current_block].ops.push(HirOp::LoadConst {
                        value: HirConst::Global(id.name.clone()),
                        span: id.span,
                    });
                    for arg in &e.args {
                        compile_call_arg(arg, ctx, e.span)?;
                    }
                    ctx.blocks[ctx.current_block].ops.push(HirOp::CallMethod {
                        argc: e.args.len() as u32,
                        span: e.span,
                    });
                }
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
                match n.callee.as_ref() {
                    Expression::Identifier(id) if id.name == "Error" => {
                        for arg in &n.args {
                            compile_call_arg(arg, ctx, n.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Type", "Error"),
                            argc: n.args.len() as u32,
                            span: n.span,
                        });
                    }
                    Expression::Identifier(id) if id.name == "Proxy" && n.args.len() == 2 => {
                        for arg in &n.args {
                            compile_call_arg(arg, ctx, n.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Proxy", "create"),
                            argc: 2,
                            span: n.span,
                        });
                    }
                    Expression::Identifier(id) if id.name == "Date" => {
                        for arg in &n.args {
                            compile_call_arg(arg, ctx, n.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Date", "create"),
                            argc: n.args.len() as u32,
                            span: n.span,
                        });
                    }
                    Expression::Identifier(id) if id.name == "Error" => {
                        for arg in &n.args {
                            compile_call_arg(arg, ctx, n.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Type", "Error"),
                            argc: n.args.len() as u32,
                            span: n.span,
                        });
                    }
                    Expression::Identifier(id) if id.name == "ReferenceError" => {
                        for arg in &n.args {
                            compile_call_arg(arg, ctx, n.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Error", "ReferenceError"),
                            argc: n.args.len() as u32,
                            span: n.span,
                        });
                    }
                    Expression::Identifier(id) if id.name == "TypeError" => {
                        for arg in &n.args {
                            compile_call_arg(arg, ctx, n.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Error", "TypeError"),
                            argc: n.args.len() as u32,
                            span: n.span,
                        });
                    }
                    Expression::Identifier(id) if id.name == "RangeError" => {
                        for arg in &n.args {
                            compile_call_arg(arg, ctx, n.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Error", "RangeError"),
                            argc: n.args.len() as u32,
                            span: n.span,
                        });
                    }
                    Expression::Identifier(id) if id.name == "SyntaxError" => {
                        for arg in &n.args {
                            compile_call_arg(arg, ctx, n.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Error", "SyntaxError"),
                            argc: n.args.len() as u32,
                            span: n.span,
                        });
                    }
                    Expression::Identifier(id) if id.name == "Symbol" => {
                        return Err(LowerError::Unsupported(
                            "Symbol is not a constructor".to_string(),
                            Some(n.span),
                        ));
                    }
                    Expression::Identifier(id) if id.name == "Int32Array" => {
                        for arg in &n.args {
                            compile_call_arg(arg, ctx, n.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("TypedArray", "Int32Array"),
                            argc: n.args.len() as u32,
                            span: n.span,
                        });
                    }
                    Expression::Identifier(id) if id.name == "Uint8Array" => {
                        for arg in &n.args {
                            compile_call_arg(arg, ctx, n.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("TypedArray", "Uint8Array"),
                            argc: n.args.len() as u32,
                            span: n.span,
                        });
                    }
                    Expression::Identifier(id) if id.name == "Uint8ClampedArray" => {
                        for arg in &n.args {
                            compile_call_arg(arg, ctx, n.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("TypedArray", "Uint8ClampedArray"),
                            argc: n.args.len() as u32,
                            span: n.span,
                        });
                    }
                    Expression::Identifier(id) if id.name == "ArrayBuffer" => {
                        for arg in &n.args {
                            compile_call_arg(arg, ctx, n.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("TypedArray", "ArrayBuffer"),
                            argc: n.args.len() as u32,
                            span: n.span,
                        });
                    }
                    Expression::Identifier(id) if id.name == "DataView" => {
                        for arg in &n.args {
                            compile_call_arg(arg, ctx, n.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("TypedArray", "DataView"),
                            argc: n.args.len() as u32,
                            span: n.span,
                        });
                    }
                    Expression::Identifier(id) if id.name == "RegExp" => {
                        for arg in &n.args {
                            compile_call_arg(arg, ctx, n.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("RegExp", "construct"),
                            argc: n.args.len() as u32,
                            span: n.span,
                        });
                    }
                    Expression::Identifier(id) => {
                        if let Some(&idx) = get_func_index(ctx)
                            .get(&id.name)
                            .or_else(|| ctx.func_index.get(&id.name))
                        {
                            if ctx.allow_function_captures || idx > u32::from(u8::MAX) {
                                compile_expression(&Expression::Identifier(id.clone()), ctx)?;
                                for arg in &n.args {
                                    compile_call_arg(arg, ctx, n.span)?;
                                }
                                ctx.blocks[ctx.current_block].ops.push(HirOp::NewMethod {
                                    argc: n.args.len() as u32,
                                    span: n.span,
                                });
                            } else {
                                for arg in &n.args {
                                    compile_call_arg(arg, ctx, n.span)?;
                                }
                                ctx.blocks[ctx.current_block].ops.push(HirOp::New {
                                    func_index: idx,
                                    argc: n.args.len() as u32,
                                    span: n.span,
                                });
                            }
                        } else {
                            compile_expression(&Expression::Identifier(id.clone()), ctx)?;
                            for arg in &n.args {
                                compile_call_arg(arg, ctx, n.span)?;
                            }
                            ctx.blocks[ctx.current_block].ops.push(HirOp::NewMethod {
                                argc: n.args.len() as u32,
                                span: n.span,
                            });
                        }
                    }
                    _ => {
                        compile_expression(n.callee.as_ref(), ctx)?;
                        for arg in &n.args {
                            compile_call_arg(arg, ctx, n.span)?;
                        }
                        ctx.blocks[ctx.current_block].ops.push(HirOp::NewMethod {
                            argc: n.args.len() as u32,
                            span: n.span,
                        });
                    }
                }
            }
        }
        Expression::ObjectLiteral(e) => {
            let proto_prop = e.properties.iter().find_map(|property| {
                let ObjectPropertyOrSpread::Property(p) = property else {
                    return None;
                };
                match &p.key {
                    ObjectPropertyKey::Static(key)
                        if key == "__proto__" && p.kind == ObjectPropertyKind::Data =>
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
                ctx.blocks[ctx.current_block]
                    .ops
                    .push(HirOp::NewObject { span: e.span });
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
            for property in &e.properties {
                match property {
                    ObjectPropertyOrSpread::Spread(expr) => {
                        ctx.blocks[ctx.current_block]
                            .ops
                            .push(HirOp::Dup { span: e.span });
                        compile_expression(expr, ctx)?;
                        ctx.blocks[ctx.current_block].ops.push(HirOp::CallBuiltin {
                            builtin: b("Object", "assign"),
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
                            if key == "__proto__" {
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
                            compile_expression(&property.value, ctx)?;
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
            load_super(ctx, s.span);
        }
        Expression::NewTarget(new_target) => {
            // An arrow reads its enclosing function's `new.target` (bound as
            // `%newtarget` when that function has arrows); elsewhere it is the frame's.
            if ctx.is_arrow && (ctx.locals.contains_key(NEW_TARGET_NAME) || ctx.outer_binding_names.contains(NEW_TARGET_NAME)) {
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

#[cfg(test)]
mod tests {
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
        let script = crate::driver::Driver::ast(&wrapped).expect("parse");
        let funcs = script_to_hir(&script).expect("lower");
        let test_fn = funcs
            .iter()
            .find(|f| f.name.as_deref() == Some("__test__"))
            .expect("__test__ exists");
        assert!(
            !test_fn.exception_regions.is_empty(),
            "__test__ should have exception regions for try/catch"
        );
        let cf = crate::ir::hir_to_bytecode(test_fn);
        assert!(
            !cf.chunk.handlers.is_empty(),
            "__test__ chunk should have handlers"
        );
        let code = &cf.chunk.code;
        let mut call_builtin_pcs: Vec<(usize, u16)> = Vec::new();
        let mut pc = 0;
        while pc + 2 < code.len() {
            if code[pc] == 0x41 {
                call_builtin_pcs.push((pc, u16::from(code[pc + 1])));
            } else if code[pc] == 0x45 && pc + 3 < code.len() {
                // Builtins past 255 use the 16-bit form.
                call_builtin_pcs.push((pc, u16::from_le_bytes([code[pc + 1], code[pc + 2]])));
            }
            pc += 1;
        }
        let decode_builtin_id = crate::runtime::builtins::resolve("Global", "decodeURIComponent")
            .expect("decodeURIComponent");
        let mut found_decode_call = false;
        for (call_pc, builtin_id) in &call_builtin_pcs {
            if *builtin_id == decode_builtin_id {
                found_decode_call = true;
                let in_range = cf
                    .chunk
                    .handlers
                    .iter()
                    .any(|h| (*call_pc as u32) >= h.try_start && (*call_pc as u32) < h.try_end);
                assert!(
                    in_range,
                    "decodeURIComponent call at pc {} should be in handler range; handlers: {:?}",
                    call_pc,
                    cf.chunk
                        .handlers
                        .iter()
                        .map(|h| (h.try_start, h.try_end))
                        .collect::<Vec<_>>()
                );
            }
        }
        assert!(
            found_decode_call,
            "should find decodeURIComponent CallBuiltin"
        );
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
fn may_use_arguments(source: &Option<std::rc::Rc<str>>, span: Span) -> bool {
    match source.as_ref().and_then(|text| text.get(span.start.byte_offset as usize..span.end.byte_offset as usize)) {
        Some(body) => body.contains("arguments") || body.contains("eval"),
        // Made by the compiler: a default constructor, a module's body.
        None => false,
    }
}
