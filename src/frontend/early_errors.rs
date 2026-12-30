use crate::fast_hash::{HashMap, HashSet};

use crate::diagnostics::{Diagnostic, ErrorCode, Span};
use crate::frontend::ast::*;

fn is_use_strict(stmt: &Statement) -> bool {
    if let Statement::Expression(e) = stmt
        && let Expression::Literal(lit) = &*e.expression
        && let LiteralValue::String(s) = &lit.value
    {
        return s == "use strict";
    }
    false
}

/// A leading string-literal statement (a directive prologue entry).
fn is_string_directive(stmt: &Statement) -> bool {
    matches!(stmt, Statement::Expression(e) if matches!(&*e.expression, Expression::Literal(lit) if matches!(lit.value, LiteralValue::String(_))))
}

/// A `"use strict"` directive the source wrote (not the one class bodies get).
fn is_written_use_strict(stmt: &Statement) -> bool {
    if let Statement::Expression(e) = stmt
        && let Expression::Literal(lit) = &*e.expression
        && lit.id.0 != u32::MAX
    {
        return is_use_strict(stmt);
    }
    false
}

fn script_is_strict(script: &Script) -> bool {
    block_is_strict(&script.body)
}

fn block_is_strict(body: &[Statement]) -> bool {
    body.iter().take_while(|statement| is_string_directive(statement)).any(is_use_strict)
}

#[derive(Debug, Clone)]
pub struct EarlyError {
    pub code: ErrorCode,
    pub message: String,
    pub span: Span,
}

impl std::fmt::Display for EarlyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({}) at {}", self.message, self.code, self.span)
    }
}

impl std::error::Error for EarlyError {}

/// What the code being checked may assume about its surroundings.
#[derive(Debug, Clone, Copy, Default)]
pub struct CheckOptions {
    /// The code is strict from the outside, as eval code is when its caller is.
    pub strict: bool,
    /// Eval code inside a method may use `super.name`.
    pub allow_super: bool,
    /// Eval code outside any function: `new.target` is a syntax error in it.
    pub no_new_target: bool,
    /// Eval code in a field initializer: `arguments` is a syntax error in it.
    pub in_field_value: bool,
}

pub fn check(script: &Script) -> Result<(), Vec<EarlyError>> {
    check_with(script, CheckOptions::default())
}

pub fn check_with(script: &Script, options: CheckOptions) -> Result<(), Vec<EarlyError>> {
    check_in_class(script, options, Vec::new())
}

/// Checks eval code that may name the private names `visible` of the classes around it.
pub fn check_in_class(script: &Script, options: CheckOptions, visible: Vec<String>) -> Result<(), Vec<EarlyError>> {
    let mut errors = Vec::new();
    check_script(script, options, visible, &mut errors);
    if errors.is_empty() {
        Ok(())
    } else {
        errors.sort_by_key(|e| (e.span.start.line, e.span.start.column));
        Err(errors)
    }
}

const STRICT_RESERVED: [&str; 2] = ["eval", "arguments"];

/// Words that are identifiers in sloppy code but reserved in strict code.
const STRICT_FUTURE_RESERVED: [&str; 9] = [
    "implements",
    "interface",
    "let",
    "package",
    "private",
    "protected",
    "public",
    "static",
    "yield",
];

fn is_simple_parameter_list(params: &[Param]) -> bool {
    params.iter().all(|param| matches!(param, Param::Ident(_)))
}

fn is_strict_reserved(name: &str) -> bool {
    STRICT_RESERVED.contains(&name)
}

fn error(errors: &mut Vec<EarlyError>, code: ErrorCode, span: Span, message: impl Into<String>) {
    errors.push(EarlyError { code, message: message.into(), span });
}

/// A name bound by a declaration or parameter: strict code reserves `eval`,
/// `arguments` and the future reserved words.
fn check_binding_name(name: &str, strict: bool, span: Span, errors: &mut Vec<EarlyError>) {
    if name == "enum" {
        error(errors, ErrorCode::EarlyStrictReserved, span, "'enum' is a reserved word");
    }
    if strict && (is_strict_reserved(name) || STRICT_FUTURE_RESERVED.contains(&name)) {
        error(
            errors,
            ErrorCode::EarlyStrictReserved,
            span,
            format!("'{name}' may not be used as binding in strict mode"),
        );
    }
}

/// A name bound by `let`, `const` or `class`, which may never be `let`.
fn check_lexical_name(name: &str, strict: bool, span: Span, errors: &mut Vec<EarlyError>) {
    if name == "let" {
        error(errors, ErrorCode::EarlyStrictReserved, span, "'let' may not be a lexically bound name");
        return;
    }
    check_binding_name(name, strict, span, errors);
}

#[derive(Clone)]
struct CheckContext {
    in_function: bool,
    in_iteration: bool,
    in_switch: bool,
    strict: bool,
    allow_super: bool,
    no_new_target: bool,
    /// In a derived class constructor (or an arrow inside one).
    allow_super_call: bool,
    iter_labels: Vec<String>,
    break_labels: Vec<String>,
    /// Private names declared by each enclosing class, innermost last.
    private_names: Vec<Vec<String>>,
    /// Inside a class field initializer, where `arguments` is not allowed.
    in_field_init: bool,
    /// Checking a parameter list: `yield` / `await` expressions are not
    /// allowed in a generator's / async function's own parameters.
    in_params: bool,
    generator: bool,
    is_async: bool,
    new_target: bool,
    /// Checking the left side of an assignment, where an object literal is a pattern.
    in_pattern: bool,
}

impl CheckContext {
    /// Outside of any function.
    fn outermost(strict: bool, private_names: Vec<String>) -> Self {
        Self {
            in_function: false,
            in_iteration: false,
            in_switch: false,
            strict,
            allow_super: false,
            no_new_target: false,
            allow_super_call: false,
            iter_labels: Vec::new(),
            break_labels: Vec::new(),
            private_names: if private_names.is_empty() { Vec::new() } else { vec![private_names] },
            in_field_init: false,
            in_params: false,
            generator: false,
            is_async: false,
            new_target: false,
            in_pattern: false,
        }
    }
}

fn param_binding_names(param: &Param) -> Vec<String> {
    match param {
        Param::Ident(name) | Param::Default(name, _) | Param::Rest(name) => vec![name.clone()],
        Param::RestPattern(binding) => binding
            .names()
            .into_iter()
            .map(std::string::ToString::to_string)
            .collect(),
        Param::ObjectPattern(props) | Param::ObjectPatternDefault(props, _) => {
            Binding::ObjectPattern(props.clone())
                .names()
                .into_iter()
                .map(std::string::ToString::to_string)
                .collect()
        }
        Param::ArrayPattern(elems) | Param::ArrayPatternDefault(elems, _) => {
            Binding::ArrayPattern(elems.clone())
                .names()
                .into_iter()
                .map(std::string::ToString::to_string)
                .collect()
        }
    }
}

fn param_default(param: &Param) -> Option<&Expression> {
    match param {
        Param::Default(_, e) | Param::ObjectPatternDefault(_, e) | Param::ArrayPatternDefault(_, e) => Some(e),
        _ => None,
    }
}

fn top_level_lexical_names(body: &Statement) -> Vec<String> {
    let mut names = Vec::new();
    let Statement::Block(block) = body else {
        return names;
    };
    for statement in &block.body {
        match statement {
            Statement::LetDecl(declaration) => {
                for declarator in &declaration.declarations {
                    names.extend(
                        declarator
                            .binding
                            .names()
                            .into_iter()
                            .map(std::string::ToString::to_string),
                    );
                }
            }
            Statement::ConstDecl(declaration) => {
                for declarator in &declaration.declarations {
                    names.extend(
                        declarator
                            .binding
                            .names()
                            .into_iter()
                            .map(std::string::ToString::to_string),
                    );
                }
            }
            Statement::ClassDecl(class_decl) => names.push(class_decl.name.clone()),
            _ => {}
        }
    }
    names
}

fn is_iteration(stmt: &Statement) -> bool {
    matches!(
        stmt,
        Statement::For(_)
            | Statement::While(_)
            | Statement::DoWhile(_)
            | Statement::ForIn(_)
            | Statement::ForOf(_)
    ) || matches!(stmt, Statement::Labeled(l) if is_iteration(&l.body))
}

fn is_forbidden_single_statement_declaration(
    stmt: &Statement,
    allow_function_declaration: bool,
) -> bool {
    match stmt {
        Statement::LetDecl(_) | Statement::ConstDecl(_) | Statement::ClassDecl(_) => true,
        Statement::FunctionDecl(f) => !allow_function_declaration || f.is_async || f.is_generator,
        Statement::Labeled(l) => {
            is_forbidden_single_statement_declaration(&l.body, allow_function_declaration)
        }
        _ => false,
    }
}

fn is_labelled_function(statement: &Statement) -> bool {
    match statement {
        Statement::Labeled(l) => matches!(&*l.body, Statement::FunctionDecl(_)) || is_labelled_function(&l.body),
        _ => false,
    }
}

fn check_single_statement_context(
    stmt: &Statement,
    allow_function_declaration: bool,
    errors: &mut Vec<EarlyError>,
) {
    if is_forbidden_single_statement_declaration(stmt, allow_function_declaration) {
        error(
            errors,
            ErrorCode::EarlyStrictReserved,
            stmt.span(),
            "declaration not allowed in single-statement context",
        );
    }
}

/// A statement in a single-statement position (`if`, loop bodies): a
/// function declaration there acts as if it were wrapped in a block.
fn check_substatement(stmt: &Statement, scope: &mut Scope, ctx: &CheckContext, errors: &mut Vec<EarlyError>) {
    if matches!(stmt, Statement::FunctionDecl(_)) {
        scope.enter_block();
        check_statement(stmt, scope, ctx, errors);
        scope.leave_block();
    } else {
        check_statement(stmt, scope, ctx, errors);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PrivateKind {
    Getter,
    Setter,
    Other,
}

fn check_class(
    name: Option<&str>,
    superclass: Option<&Expression>,
    body: &ClassBody,
    span: Span,
    scope: &mut Scope,
    ctx: &CheckContext,
    errors: &mut Vec<EarlyError>,
) {
    // All parts of a class are strict.
    let mut class_ctx = ctx.clone();
    class_ctx.strict = true;
    if let Some(name) = name {
        check_lexical_name(name, true, span, errors);
    }
    if let Some(superclass) = superclass {
        check_expression(superclass, scope, &class_ctx, errors);
    }

    let mut declared: HashMap<&str, (PrivateKind, bool)> = HashMap::default();
    let mut constructors = 0;
    for member in &body.members {
        match &member.key {
            ClassMemberKey::PrivateIdent(private) => {
                if private.split('@').next() == Some("__liora_#constructor") {
                    error(errors, ErrorCode::EarlyStrictReserved, member.span, "'#constructor' is not a valid private name");
                }
                let kind = match &member.kind {
                    ClassMemberKind::Get(_) => PrivateKind::Getter,
                    ClassMemberKind::Set(_) => PrivateKind::Setter,
                    _ => PrivateKind::Other,
                };
                match declared.get(private.as_str()) {
                    None => {
                        declared.insert(private, (kind, member.is_static));
                    }
                    Some(&(previous, was_static)) => {
                        let accessor_pair = matches!(
                            (previous, kind),
                            (PrivateKind::Getter, PrivateKind::Setter) | (PrivateKind::Setter, PrivateKind::Getter)
                        ) && was_static == member.is_static;
                        if accessor_pair {
                            declared.insert(private, (PrivateKind::Other, member.is_static));
                        } else {
                            error(
                                errors,
                                ErrorCode::EarlyDuplicateLexical,
                                member.span,
                                format!("duplicate private name '{private}'"),
                            );
                        }
                    }
                }
            }
            ClassMemberKey::Ident(key) => match &member.kind {
                ClassMemberKind::Field(_) if key == "constructor" || (member.is_static && key == "prototype") => {
                    error(errors, ErrorCode::EarlyStrictReserved, member.span, format!("a class field may not be named '{key}'"));
                }
                ClassMemberKind::Method(f) if key == "constructor" && !member.is_static => {
                    if f.is_generator || f.is_async {
                        error(errors, ErrorCode::EarlyStrictReserved, member.span, "a class constructor may not be a generator or async");
                    }
                    constructors += 1;
                }
                ClassMemberKind::Get(_) | ClassMemberKind::Set(_) if key == "constructor" && !member.is_static => {
                    error(errors, ErrorCode::EarlyStrictReserved, member.span, "a class constructor may not be an accessor");
                }
                ClassMemberKind::Method(_) | ClassMemberKind::Get(_) | ClassMemberKind::Set(_)
                    if key == "prototype" && member.is_static =>
                {
                    error(errors, ErrorCode::EarlyStrictReserved, member.span, "a static class method may not be named 'prototype'");
                }
                _ => {}
            },
            ClassMemberKey::Computed(_) => {}
        }
    }
    if constructors > 1 {
        error(errors, ErrorCode::EarlyStrictReserved, span, "a class may only have one constructor");
    }
    class_ctx.private_names.push(declared.keys().map(|k| k.to_string()).collect());

    for member in &body.members {
        if let ClassMemberKey::Computed(expr) = &member.key {
            check_expression(expr, scope, &class_ctx, errors);
        }
        match &member.kind {
            ClassMemberKind::Method(func) | ClassMemberKind::Get(func) | ClassMemberKind::Set(func) => {
                let wanted = match &member.kind {
                    ClassMemberKind::Get(_) => Some(0),
                    ClassMemberKind::Set(_) => Some(1),
                    _ => None,
                };
                let rest = func.params.iter().any(|p| p.is_rest());
                if wanted.is_some_and(|n| func.params.len() != n) || (wanted == Some(1) && rest) {
                    error(errors, ErrorCode::EarlyStrictReserved, func.span, "wrong number of parameters for an accessor");
                }
                check_function(
                    FunctionInfo {
                        span: func.span,
                        name: None,
                        params: &func.params,
                        body: FunctionBody::Block(&func.body),
                        is_arrow: false,
                        unique_params: true,
                        is_generator: func.is_generator,
                        is_async: func.is_async,
                        allow_super: true,
                        allow_super_call: superclass.is_some()
                            && !member.is_static
                            && matches!(&member.kind, ClassMemberKind::Method(_))
                            && matches!(&member.key, ClassMemberKey::Ident(k) if k == "constructor"),
                        allow_new_target: true,
                    },
                    scope,
                    &class_ctx,
                    errors,
                );
            }
            ClassMemberKind::Field(Some(init)) => {
                let mut field_ctx = class_ctx.clone();
                field_ctx.in_field_init = true;
                field_ctx.allow_super = true;
                field_ctx.allow_super_call = false;
                field_ctx.in_function = true;
                field_ctx.new_target = true;
                field_ctx.generator = false;
                field_ctx.is_async = false;
                field_ctx.in_params = false;
                scope.enter_function();
                check_expression(init, scope, &field_ctx, errors);
                scope.leave_function();
            }
            ClassMemberKind::Field(None) => {}
        }
    }
}

/// Whether a body starts with `"use strict"`, and whether the source wrote it.
pub(super) fn body_strictness(body: &Statement) -> (bool, bool) {
    match body {
        Statement::Block(block) => {
            (block_is_strict(&block.body), block.body.iter().take_while(|s| is_string_directive(s)).any(is_written_use_strict))
        }
        Statement::Later(later) => (later.strict, later.written_strict),
        _ => (false, false),
    }
}

/// The parameters a body declares again.
pub(super) fn clashes(params: &[Param], body: &Statement) -> Box<[String]> {
    let lexicals = top_level_lexical_names(body);
    params.iter().flat_map(param_binding_names).filter(|name| lexicals.contains(name)).collect()
}

/// The early errors of a function's body, apart from those its parameters or its place cause.
pub(super) fn check_body(body: &Statement, strict: bool) -> Vec<EarlyError> {
    let ctx = CheckContext { in_function: true, new_target: true, ..CheckContext::outermost(strict, Vec::new()) };
    let mut errors = Vec::new();
    if let Statement::Block(block) = body {
        let mut scope = Scope::new();
        block.body.iter().for_each(|statement| check_statement(statement, &mut scope, &ctx, &mut errors));
    }
    errors
}

enum FunctionBody<'a> {
    Block(&'a Statement),
    Expression(&'a Expression),
}

struct FunctionInfo<'a> {
    span: Span,
    /// The function's own name, checked under the function's strictness.
    name: Option<&'a str>,
    params: &'a [Param],
    body: FunctionBody<'a>,
    is_arrow: bool,
    /// Arrows and methods may never repeat a parameter name.
    unique_params: bool,
    is_generator: bool,
    is_async: bool,
    allow_super: bool,
    allow_super_call: bool,
    allow_new_target: bool,
}

fn check_function(info: FunctionInfo<'_>, scope: &mut Scope, ctx: &CheckContext, errors: &mut Vec<EarlyError>) {
    let (body_strict, written_strict) = match info.body {
        FunctionBody::Block(body) => body_strictness(body),
        FunctionBody::Expression(_) => (false, false),
    };
    let strict = ctx.strict || body_strict;
    let simple = is_simple_parameter_list(info.params);
    if written_strict && !simple {
        error(
            errors,
            ErrorCode::EarlyStrictReserved,
            info.span,
            "strict function body cannot be used with non-simple parameter list",
        );
    }
    if let Some(name) = info.name {
        check_binding_name(name, strict, info.span, errors);
    }
    let lexicals = match info.body {
        FunctionBody::Block(Statement::Later(later)) => later.clashes.to_vec(),
        FunctionBody::Block(block) => top_level_lexical_names(block),
        FunctionBody::Expression(_) => Vec::new(),
    };
    let mut seen = HashSet::default();
    for param in info.params {
        for name in param_binding_names(param) {
            check_binding_name(&name, strict, info.span, errors);
            if lexicals.contains(&name) {
                error(
                    errors,
                    ErrorCode::EarlyDuplicateLexical,
                    info.span,
                    format!("parameter '{name}' conflicts with lexical declaration in function body"),
                );
            }
            if !seen.insert(name.clone()) && (strict || !simple || info.unique_params) {
                error(errors, ErrorCode::EarlyDuplicateParam, info.span, format!("duplicate parameter name '{name}'"));
            }
        }
    }
    let mut fn_ctx = CheckContext {
        in_function: true,
        in_iteration: false,
        in_switch: false,
        strict,
        allow_super: if info.is_arrow { ctx.allow_super } else { info.allow_super },
        allow_super_call: if info.is_arrow { ctx.allow_super_call } else { info.allow_super_call },
        no_new_target: ctx.no_new_target,
        iter_labels: Vec::new(),
        break_labels: Vec::new(),
        private_names: ctx.private_names.clone(),
        in_field_init: (info.is_arrow || !ctx.in_function) && ctx.in_field_init,
        in_params: true,
        generator: if info.is_arrow { ctx.generator } else { info.is_generator },
        is_async: info.is_async || (info.is_arrow && ctx.is_async),
        new_target: if info.is_arrow { ctx.new_target } else { info.allow_new_target },
        in_pattern: false,
    };
    scope.enter_function();
    for param in info.params {
        match param {
            Param::ObjectPattern(props) | Param::ObjectPatternDefault(props, _) => check_props_exprs(props, scope, &fn_ctx, errors),
            Param::ArrayPattern(elems) | Param::ArrayPatternDefault(elems, _) => check_elems_exprs(elems, scope, &fn_ctx, errors),
            Param::RestPattern(binding) => check_binding_exprs(binding, scope, &fn_ctx, errors),
            _ => {}
        }
        if let Some(default) = param_default(param) {
            check_expression(default, scope, &fn_ctx, errors);
        }
    }
    fn_ctx.in_params = false;
    if info.is_arrow {
        fn_ctx.generator = false;
    }
    match info.body {
        // The body's statements live in the function's own level.
        FunctionBody::Block(Statement::Block(block)) => {
            for statement in &block.body {
                check_statement(statement, scope, &fn_ctx, errors);
            }
        }
        FunctionBody::Block(Statement::Later(later)) => {
            if fn_ctx.in_field_init && later.free.iter().any(|name| &**name == "arguments") {
                error(errors, ErrorCode::EarlyStrictReserved, info.span, "'arguments' is not allowed in a class field initializer");
            }
            errors.extend(later.errors.iter().flat_map(|errors| errors[usize::from(strict)].iter().cloned()));
        }
        FunctionBody::Block(block) => check_statement(block, scope, &fn_ctx, errors),
        FunctionBody::Expression(expr) => check_expression(expr, scope, &fn_ctx, errors),
    }
    scope.leave_function();
}

/// Private names are keyed `__liora_#name` (see the parser).
fn is_private_name(name: &str) -> bool {
    name.starts_with("__liora_#")
}

fn is_private_member(expression: &Expression) -> bool {
    matches!(expression, Expression::Member(m) if matches!(&m.property, MemberProperty::Identifier(p) if is_private_name(p)))
}

/// Strict code rejects a call as an assignment or update target; sloppy code
/// throws a ReferenceError when the expression runs.
fn check_call_target_strict(target: &Expression, strict: bool, errors: &mut Vec<EarlyError>) {
    if strict && matches!(target, Expression::Call(_)) {
        error(errors, ErrorCode::EarlyInvalidAssignmentTarget, target.span(), "invalid assignment target");
    }
}

fn check_expression(
    expression: &Expression,
    scope: &mut Scope,
    ctx: &CheckContext,
    errors: &mut Vec<EarlyError>,
) {
    match expression {
        Expression::Literal(literal) => {
            if ctx.strict && literal.legacy_octal {
                error(errors, ErrorCode::EarlyStrictReserved, literal.span, "octal literals and octal escape sequences are not allowed in strict mode");
            }
        }
        Expression::This(_) | Expression::Target(_) => {}
        Expression::Identifier(identifier) => {
            if identifier.name == "enum" {
                error(errors, ErrorCode::EarlyStrictReserved, identifier.span, "'enum' is a reserved word");
            }
            if ctx.strict && STRICT_FUTURE_RESERVED.contains(&identifier.name.as_str()) {
                error(
                    errors,
                    ErrorCode::EarlyStrictReserved,
                    identifier.span,
                    format!("'{}' is a reserved word in strict mode", identifier.name),
                );
            }
            if ctx.in_field_init && identifier.name == "arguments" {
                error(errors, ErrorCode::EarlyStrictReserved, identifier.span, "'arguments' is not allowed in class field initializer");
            }
        }
        Expression::Super(super_expr) => {
            if !ctx.allow_super {
                error(errors, ErrorCode::EarlyStrictReserved, super_expr.span, "super is not allowed in this function context");
            }
        }
        Expression::Binary(b) => {
            if b.op == BinaryOp::In
                && let Expression::Literal(LiteralExpr { value: LiteralValue::String(name), .. }) = &*b.left
                && is_private_name(name)
                && !ctx.private_names.iter().any(|names| names.iter().any(|n| n == name))
            {
                error(errors, ErrorCode::EarlyStrictReserved, b.span, format!("private name '{name}' is not declared in an enclosing class"));
            }
            check_expression(&b.left, scope, ctx, errors);
            check_expression(&b.right, scope, ctx, errors);
        }
        Expression::Unary(u) => {
            if u.op == UnaryOp::Delete {
                if is_private_member(&u.argument) {
                    error(errors, ErrorCode::EarlyStrictReserved, u.span, "private fields cannot be deleted");
                }
                if ctx.strict && matches!(&*u.argument, Expression::Identifier(_)) {
                    error(errors, ErrorCode::EarlyStrictReserved, u.span, "delete of an unqualified identifier in strict mode");
                }
            }
            check_expression(&u.argument, scope, ctx, errors)
        }
        Expression::Call(c) => {
            if matches!(&*c.callee, Expression::Super(_)) && ctx.allow_super && !ctx.allow_super_call {
                error(errors, ErrorCode::EarlyStrictReserved, c.span, "super() is only valid in a derived class constructor");
            }
            check_expression(&c.callee, scope, ctx, errors);
            for arg in &c.args {
                match arg {
                    CallArg::Expr(expr) | CallArg::Spread(expr) => {
                        check_expression(expr, scope, ctx, errors)
                    }
                }
            }
        }
        Expression::Assign(a) => {
            check_call_target_strict(&a.left, ctx.strict, errors);
            if ctx.strict
                && let Expression::Identifier(identifier) = &*a.left
                && is_strict_reserved(&identifier.name)
            {
                error(
                    errors,
                    ErrorCode::EarlyStrictReserved,
                    identifier.span,
                    format!("'{}' may not be assigned in strict mode", identifier.name),
                );
            }
            if matches!(&*a.left, Expression::ObjectLiteral(_) | Expression::ArrayLiteral(_))
                && let Some(pattern) = crate::frontend::parser::assignment_binding(&a.left)
            {
                check_assigned_names(&pattern, a.span, ctx, errors);
            }
            let pattern = matches!(&*a.left, Expression::ObjectLiteral(_) | Expression::ArrayLiteral(_));
            if pattern {
                let inside = CheckContext { in_pattern: true, ..ctx.clone() };
                check_expression(&a.left, scope, &inside, errors);
            } else {
                check_expression(&a.left, scope, ctx, errors);
            }
            check_expression(&a.right, scope, ctx, errors);
        }
        Expression::Conditional(c) => {
            check_expression(&c.condition, scope, ctx, errors);
            check_expression(&c.then_expr, scope, ctx, errors);
            check_expression(&c.else_expr, scope, ctx, errors);
        }
        Expression::ObjectLiteral(object_literal) => {
            let mut protos = 0;
            for property_or_spread in &object_literal.properties {
                match property_or_spread {
                    ObjectPropertyOrSpread::Spread(expr) => {
                        check_expression(expr, scope, ctx, errors)
                    }
                    ObjectPropertyOrSpread::Property(property) => {
                        if let ObjectPropertyKey::Computed(expr) = &property.key {
                            check_expression(expr, scope, ctx, errors);
                        }
                        check_expression(&property.value, scope, ctx, errors);
                        if let Expression::FunctionExpr(function) = &property.value {
                            let wanted = match property.kind {
                                ObjectPropertyKind::Get => Some(0),
                                ObjectPropertyKind::Set => Some(1),
                                ObjectPropertyKind::Data => None,
                            };
                            let rest = function.params.iter().any(|p| matches!(p, Param::RestPattern(_) | Param::Rest(_)));
                            if wanted.is_some_and(|n| function.params.len() != n) || (property.kind == ObjectPropertyKind::Set && rest) {
                                error(errors, ErrorCode::EarlyStrictReserved, function.span, "wrong number of parameters for an accessor");
                            }
                        }
                        let named_proto = matches!(&property.key, ObjectPropertyKey::Static(k) if k == "__proto__")
                            && property.kind == ObjectPropertyKind::Data
                            && !matches!(&property.value, Expression::FunctionExpr(f) if f.is_method)
                            && !matches!(&property.value, Expression::Identifier(i) if i.name == "__proto__");
                        if named_proto {
                            protos += 1;
                            if protos == 2 && !ctx.in_pattern {
                                error(errors, ErrorCode::EarlyStrictReserved, object_literal.span, "duplicate __proto__ property");
                            }
                        }
                    }
                }
            }
        }
        Expression::ArrayLiteral(array_literal) => {
            for element in &array_literal.elements {
                match element {
                    ArrayElement::Expr(expr) | ArrayElement::Spread(expr) => {
                        check_expression(expr, scope, ctx, errors)
                    }
                    ArrayElement::Hole => {}
                }
            }
        }
        Expression::Member(member) => {
            if let MemberProperty::Identifier(property) = &member.property
                && is_private_name(property)
            {
                if matches!(&*member.object, Expression::Super(_)) {
                    error(errors, ErrorCode::EarlyStrictReserved, member.span, "private names cannot be accessed through super");
                } else if !ctx.private_names.iter().any(|names| names.iter().any(|n| n == property))
                {
                    error(
                        errors,
                        ErrorCode::EarlyStrictReserved,
                        member.span,
                        format!("private name '{property}' is not declared in an enclosing class"),
                    );
                }
            }
            check_expression(&member.object, scope, ctx, errors);
            if let MemberProperty::Expression(expr) = &member.property {
                check_expression(expr, scope, ctx, errors);
            }
        }
        Expression::FunctionExpr(function) => check_function(
            FunctionInfo {
                span: function.span,
                name: if function.inferred_name { None } else { function.name.as_deref() },
                params: &function.params,
                body: FunctionBody::Block(&function.body),
                is_arrow: false,
                unique_params: function.is_method,
                is_generator: function.is_generator,
                is_async: function.is_async,
                allow_super: function.is_method,
                allow_super_call: false,
                allow_new_target: true,
            },
            scope,
            ctx,
            errors,
        ),
        Expression::ArrowFunction(arrow) => check_function(
            FunctionInfo {
                span: arrow.span,
                name: None,
                params: &arrow.params,
                body: match &arrow.body {
                    ArrowBody::Block(block) => FunctionBody::Block(block),
                    ArrowBody::Expression(expr) => FunctionBody::Expression(expr),
                },
                is_arrow: true,
                unique_params: true,
                is_generator: false,
                is_async: arrow.is_async,
                allow_super: false,
                allow_super_call: false,
                allow_new_target: true,
            },
            scope,
            ctx,
            errors,
        ),
        Expression::PrefixIncrement(postfix)
        | Expression::PrefixDecrement(postfix)
        | Expression::PostfixIncrement(postfix)
        | Expression::PostfixDecrement(postfix) => {
            check_call_target_strict(&postfix.argument, ctx.strict, errors);
            if ctx.strict
                && let Expression::Identifier(identifier) = &*postfix.argument
                && is_strict_reserved(&identifier.name)
            {
                error(
                    errors,
                    ErrorCode::EarlyStrictReserved,
                    identifier.span,
                    format!("'{}' may not be updated in strict mode", identifier.name),
                );
            }
            check_expression(&postfix.argument, scope, ctx, errors)
        }
        Expression::New(new_expression) => {
            check_expression(&new_expression.callee, scope, ctx, errors);
            for arg in &new_expression.args {
                match arg {
                    CallArg::Expr(expr) | CallArg::Spread(expr) => {
                        check_expression(expr, scope, ctx, errors)
                    }
                }
            }
        }
        Expression::ClassExpr(class_expression) => check_class(
            class_expression.name.as_deref(),
            class_expression.superclass.as_deref(),
            &class_expression.body,
            class_expression.span,
            scope,
            ctx,
            errors,
        ),
        Expression::LogicalAssign(logical_assign) => {
            check_call_target_strict(&logical_assign.left, ctx.strict, errors);
            if ctx.strict
                && let Expression::Identifier(identifier) = &*logical_assign.left
                && is_strict_reserved(&identifier.name)
            {
                error(errors, ErrorCode::EarlyStrictReserved, identifier.span, format!("'{}' may not be assigned in strict mode", identifier.name));
            }
            check_expression(&logical_assign.left, scope, ctx, errors);
            check_expression(&logical_assign.right, scope, ctx, errors);
        }
        Expression::Yield(yield_expression) => {
            if ctx.in_params && ctx.generator {
                error(errors, ErrorCode::EarlyStrictReserved, yield_expression.span, "yield is not allowed in generator parameters");
            }
            if let Some(argument) = &yield_expression.argument {
                check_expression(argument, scope, ctx, errors);
            }
        }
        Expression::NewTarget(target) => {
            if !ctx.new_target {
                error(errors, ErrorCode::EarlyReturnOutsideFunction, target.span, "new.target is only allowed in functions");
            }
        }
        Expression::Await(await_expression) => {
            if ctx.in_params && ctx.is_async {
                error(errors, ErrorCode::EarlyStrictReserved, await_expression.span, "await is not allowed in async function parameters");
            }
            check_expression(&await_expression.argument, scope, ctx, errors)
        }
    }
}

fn check_script(script: &Script, options: CheckOptions, visible: Vec<String>, errors: &mut Vec<EarlyError>) {
    let mut scope = Scope::new();
    let script_strict = options.strict || script_is_strict(script);
    let mut ctx = CheckContext::outermost(script_strict, visible);
    ctx.allow_super = options.allow_super;
    ctx.no_new_target = options.no_new_target;
    ctx.in_field_init = options.in_field_value;
    for stmt in &script.body {
        check_statement(stmt, &mut scope, &ctx, errors);
    }
}

fn declare_lexical(name: &str, span: Span, scope: &mut Scope, errors: &mut Vec<EarlyError>) {
    if scope.add_lexical(name, span, LexicalKind::Lexical).is_err() {
        error(errors, ErrorCode::EarlyDuplicateLexical, span, format!("duplicate lexical declaration '{name}'"));
    }
}

fn declare_var(name: &str, span: Span, scope: &mut Scope, errors: &mut Vec<EarlyError>) {
    if !scope.add_var(name) {
        error(errors, ErrorCode::EarlyDuplicateLexical, span, format!("'{name}' is already declared as a lexical binding"));
    }
}

fn iteration_context(ctx: &CheckContext) -> CheckContext {
    let mut iter_ctx = ctx.clone();
    iter_ctx.in_iteration = true;
    iter_ctx
}

fn check_props_exprs(props: &[ObjectPatternProp], scope: &mut Scope, ctx: &CheckContext, errors: &mut Vec<EarlyError>) {
    for prop in props {
        if let Some(computed) = &prop.computed {
            check_expression(computed, scope, ctx, errors);
        }
        if let Some(default) = &prop.default_init {
            check_expression(default, scope, ctx, errors);
        }
        match &prop.target {
            ObjectPatternTarget::Ident(_) => {}
            ObjectPatternTarget::Expr(target) => check_expression(target, scope, ctx, errors),
            ObjectPatternTarget::Pattern(binding) => check_binding_exprs(binding, scope, ctx, errors),
        }
    }
}

fn check_elems_exprs(elems: &[ArrayPatternElem], scope: &mut Scope, ctx: &CheckContext, errors: &mut Vec<EarlyError>) {
    for elem in elems {
        if let Some(binding) = &elem.binding {
            check_binding_exprs(binding, scope, ctx, errors);
        }
        if let Some(default) = &elem.default_init {
            check_expression(default, scope, ctx, errors);
        }
    }
}

/// The expressions inside a pattern: computed keys, defaults and member targets.
fn check_binding_exprs(binding: &Binding, scope: &mut Scope, ctx: &CheckContext, errors: &mut Vec<EarlyError>) {
    match binding {
        Binding::Ident(_) => {}
        Binding::Target(target) => check_expression(target, scope, ctx, errors),
        Binding::ObjectPattern(props) => check_props_exprs(props, scope, ctx, errors),
        Binding::ArrayPattern(elems) => check_elems_exprs(elems, scope, ctx, errors),
    }
}

/// Names a pattern assigns to: strict code may not assign `eval`, `arguments` or reserved words.
fn check_assigned_names(binding: &Binding, span: Span, ctx: &CheckContext, errors: &mut Vec<EarlyError>) {
    if !ctx.strict {
        return;
    }
    for name in binding.names() {
        if is_strict_reserved(name) || STRICT_FUTURE_RESERVED.contains(&name) {
            error(errors, ErrorCode::EarlyStrictReserved, span, format!("'{name}' may not be assigned in strict mode"));
        }
    }
}

fn check_for_in_of_left(left: &ForInOfLeft, span: Span, scope: &mut Scope, ctx: &CheckContext, errors: &mut Vec<EarlyError>) {
    match left {
        ForInOfLeft::LetDecl(n) | ForInOfLeft::ConstDecl(n) => {
            check_lexical_name(n, ctx.strict, span, errors);
            declare_lexical(n, span, scope, errors);
        }
        ForInOfLeft::LetBinding(binding) | ForInOfLeft::ConstBinding(binding) => {
            check_binding_exprs(binding, scope, ctx, errors);
            let mut seen = HashSet::default();
            for name in binding.names() {
                check_lexical_name(name, ctx.strict, span, errors);
                if !seen.insert(name) {
                    error(errors, ErrorCode::EarlyDuplicateLexical, span, format!("duplicate lexical declaration '{name}'"));
                }
                declare_lexical(name, span, scope, errors);
            }
        }
        ForInOfLeft::VarDecl(n) => {
            check_binding_name(n, ctx.strict, span, errors);
            declare_var(n, span, scope, errors);
        }
        ForInOfLeft::VarBinding(binding) => {
            check_binding_exprs(binding, scope, ctx, errors);
            for name in binding.names() {
                check_binding_name(name, ctx.strict, span, errors);
                declare_var(name, span, scope, errors);
            }
        }
        ForInOfLeft::Identifier(name) => check_assigned_names(&Binding::Ident(name.clone()), span, ctx, errors),
        ForInOfLeft::Pattern(binding) => {
            if let Binding::Target(target) = binding {
                check_call_target_strict(target, ctx.strict, errors);
            }
            check_assigned_names(binding, span, ctx, errors);
            check_binding_exprs(binding, scope, ctx, errors);
        }
    }
}

fn check_statement(
    stmt: &Statement,
    scope: &mut Scope,
    ctx: &CheckContext,
    errors: &mut Vec<EarlyError>,
) {
    match stmt {
        // `check_function` has what was found in it.
        Statement::Later(_) => {}
        Statement::Block(b) => {
            scope.enter_block();
            for s in &b.body {
                check_statement(s, scope, ctx, errors);
            }
            scope.leave_block();
        }
        Statement::Labeled(l) => {
            check_single_statement_context(&l.body, !ctx.strict, errors);
            if l.label == "enum" {
                error(errors, ErrorCode::EarlyStrictReserved, l.span, "'enum' is a reserved word");
            }
            if ctx.strict && matches!(l.label.as_str(), "yield" | "let" | "implements" | "interface" | "package" | "private" | "protected" | "public" | "static") {
                error(
                    errors,
                    ErrorCode::EarlyStrictReserved,
                    l.span,
                    format!("'{}' may not be used as a label in strict mode", l.label),
                );
            }
            if ctx.break_labels.contains(&l.label) {
                error(errors, ErrorCode::EarlyDuplicateLexical, l.span, format!("label '{}' has already been declared", l.label));
            }
            let mut new_ctx = ctx.clone();
            new_ctx.break_labels.push(l.label.clone());
            if is_iteration(&l.body) {
                new_ctx.iter_labels.push(l.label.clone());
            }
            check_statement(&l.body, scope, &new_ctx, errors);
        }
        Statement::ClassDecl(c) => {
            check_class(Some(&c.name), c.superclass.as_deref(), &c.body, c.span, scope, ctx, errors);
            declare_lexical(&c.name, c.span, scope, errors);
        }
        Statement::FunctionDecl(f) => {
            if scope.at_function_top() {
                check_binding_name(&f.name, ctx.strict, f.span, errors);
                declare_var(&f.name, f.span, scope, errors);
            } else {
                // In a block: lexical, though sloppy code may repeat a plain
                // function declaration (Annex B).
                let kind = if !ctx.strict && !f.is_async && !f.is_generator {
                    LexicalKind::PlainFunction
                } else {
                    LexicalKind::Lexical
                };
                check_binding_name(&f.name, ctx.strict, f.span, errors);
                if scope.add_lexical(&f.name, f.span, kind).is_err() {
                    error(errors, ErrorCode::EarlyDuplicateLexical, f.span, format!("duplicate lexical declaration '{}'", f.name));
                }
            }
            check_function(
                FunctionInfo {
                    span: f.span,
                    name: Some(&f.name),
                    params: &f.params,
                    body: FunctionBody::Block(&f.body),
                    is_arrow: false,
                    unique_params: false,
                    is_generator: f.is_generator,
                    is_async: f.is_async,
                    allow_super: !ctx.in_function && ctx.allow_super,
                    allow_super_call: false,
                    allow_new_target: ctx.in_function || !ctx.no_new_target,
                },
                scope,
                ctx,
                errors,
            );
        }
        Statement::Return(r) => {
            if let Some(argument) = &r.argument {
                check_expression(argument, scope, ctx, errors);
            }
            if !ctx.in_function {
                error(errors, ErrorCode::EarlyReturnOutsideFunction, r.span, "illegal return statement outside function");
            }
        }
        Statement::Break(b) => {
            if let Some(ref label) = b.label {
                if !ctx.break_labels.contains(label) {
                    error(errors, ErrorCode::EarlyUnknownLabel, b.span, format!("unknown label '{}'", label));
                }
            } else if !ctx.in_iteration && !ctx.in_switch {
                error(
                    errors,
                    ErrorCode::EarlyBreakOutsideIteration,
                    b.span,
                    "illegal break statement: not inside iteration or switch",
                );
            }
        }
        Statement::Continue(c) => {
            if let Some(ref label) = c.label {
                if !ctx.iter_labels.contains(label) {
                    error(errors, ErrorCode::EarlyContinueUnknownLabel, c.span, format!("unknown label '{}'", label));
                }
            } else if !ctx.in_iteration {
                error(
                    errors,
                    ErrorCode::EarlyContinueOutsideIteration,
                    c.span,
                    "illegal continue statement: not inside iteration",
                );
            }
        }
        Statement::LetDecl(d) => {
            for decl in &d.declarations {
                check_binding_exprs(&decl.binding, scope, ctx, errors);
                if let Some(init) = &decl.init {
                    check_expression(init, scope, ctx, errors);
                }
                for name in decl.binding.names() {
                    check_lexical_name(name, ctx.strict, decl.span, errors);
                    declare_lexical(name, decl.span, scope, errors);
                }
            }
        }
        Statement::ConstDecl(d) => {
            for decl in &d.declarations {
                check_binding_exprs(&decl.binding, scope, ctx, errors);
                if let Some(init) = &decl.init {
                    check_expression(init, scope, ctx, errors);
                }
                for name in decl.binding.names() {
                    check_lexical_name(name, ctx.strict, decl.span, errors);
                    declare_lexical(name, decl.span, scope, errors);
                }
            }
        }
        Statement::VarDecl(d) => {
            for decl in &d.declarations {
                check_binding_exprs(&decl.binding, scope, ctx, errors);
                if let Some(init) = &decl.init {
                    check_expression(init, scope, ctx, errors);
                }
                for name in decl.binding.names() {
                    check_binding_name(name, ctx.strict, decl.span, errors);
                    declare_var(name, decl.span, scope, errors);
                }
            }
        }
        Statement::If(i) => {
            check_expression(&i.condition, scope, ctx, errors);
            check_single_statement_context(&i.then_branch, !ctx.strict, errors);
            if is_labelled_function(&i.then_branch) || i.else_branch.as_deref().is_some_and(is_labelled_function) {
                error(errors, ErrorCode::EarlyStrictReserved, i.span, "a labelled function cannot be the body of an if statement");
            }
            check_substatement(&i.then_branch, scope, ctx, errors);
            if let Some(else_b) = &i.else_branch {
                check_single_statement_context(else_b, !ctx.strict, errors);
                check_substatement(else_b, scope, ctx, errors);
            }
        }
        Statement::With(w) => {
            check_expression(&w.object, scope, ctx, errors);
            check_single_statement_context(&w.body, false, errors);
            if ctx.strict {
                error(errors, ErrorCode::EarlyStrictReserved, w.span, "'with' is not allowed in strict mode");
            }
            check_substatement(&w.body, scope, ctx, errors);
        }
        Statement::While(w) => {
            check_expression(&w.condition, scope, ctx, errors);
            check_single_statement_context(&w.body, false, errors);
            check_substatement(&w.body, scope, &iteration_context(ctx), errors);
        }
        Statement::DoWhile(d) => {
            check_expression(&d.condition, scope, ctx, errors);
            check_single_statement_context(&d.body, false, errors);
            check_substatement(&d.body, scope, &iteration_context(ctx), errors);
        }
        Statement::For(f) => {
            scope.enter_block();
            if let Some(ref init) = f.init {
                check_statement(init, scope, ctx, errors);
            }
            if let Some(condition) = &f.condition {
                check_expression(condition, scope, ctx, errors);
            }
            if let Some(update) = &f.update {
                check_expression(update, scope, ctx, errors);
            }
            check_single_statement_context(&f.body, false, errors);
            check_substatement(&f.body, scope, &iteration_context(ctx), errors);
            scope.leave_block();
        }
        Statement::ForIn(f) => {
            scope.enter_block();
            if f.var_init && ctx.strict {
                error(errors, ErrorCode::EarlyStrictReserved, f.span, "for-in declaration cannot have an initializer in strict mode");
            }
            check_expression(&f.right, scope, ctx, errors);
            check_for_in_of_left(&f.left, f.span, scope, ctx, errors);
            check_single_statement_context(&f.body, false, errors);
            check_substatement(&f.body, scope, &iteration_context(ctx), errors);
            scope.leave_block();
        }
        Statement::ForOf(f) => {
            scope.enter_block();
            check_expression(&f.right, scope, ctx, errors);
            check_for_in_of_left(&f.left, f.span, scope, ctx, errors);
            check_single_statement_context(&f.body, false, errors);
            check_substatement(&f.body, scope, &iteration_context(ctx), errors);
            scope.leave_block();
        }
        Statement::Switch(s) => {
            check_expression(&s.discriminant, scope, ctx, errors);
            let mut switch_ctx = ctx.clone();
            switch_ctx.in_switch = true;
            // All cases share one block scope.
            scope.enter_block();
            if s.cases.iter().filter(|case| case.test.is_none()).count() > 1 {
                error(errors, ErrorCode::EarlyStrictReserved, s.span, "a switch has one default clause at most");
            }
            for case in &s.cases {
                if let Some(test) = &case.test {
                    check_expression(test, scope, &switch_ctx, errors);
                }
                for stmt in &case.body {
                    check_statement(stmt, scope, &switch_ctx, errors);
                }
            }
            scope.leave_block();
        }
        Statement::Expression(expr_stmt) => {
            check_expression(&expr_stmt.expression, scope, ctx, errors)
        }
        Statement::Empty(_) => {}
        Statement::Throw(throw_stmt) => check_expression(&throw_stmt.argument, scope, ctx, errors),
        Statement::Try(t) => {
            check_statement(&t.body, scope, ctx, errors);
            if let Some(ref c) = t.catch_body {
                // The catch parameter shares the catch block's scope: the
                // block may not redeclare it lexically.
                scope.enter_block();
                if let Some(param) = &t.catch_param {
                    check_binding_name(param, ctx.strict, t.span, errors);
                    let _ = scope.add_lexical(param, t.span, LexicalKind::CatchParam);
                }
                match c.as_ref() {
                    Statement::Block(block) => {
                        for s in &block.body {
                            match (s, t.catch_param.as_deref()) {
                                (Statement::Block(inner), Some(param)) if param.starts_with("__catch_param_") => {
                                    for s in &inner.body {
                                        check_statement(s, scope, ctx, errors);
                                    }
                                }
                                _ => check_statement(s, scope, ctx, errors),
                            }
                        }
                    }
                    other => check_statement(other, scope, ctx, errors),
                }
                scope.leave_block();
            }
            if let Some(ref f) = t.finally_body {
                check_statement(f, scope, ctx, errors);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LexicalKind {
    Lexical,
    /// A plain function declared in a block of sloppy code, which another
    /// such declaration may repeat.
    PlainFunction,
    /// A simple catch parameter, which `var` may redeclare (Annex B).
    CatchParam,
}

struct Level {
    lexical: HashMap<String, (Span, LexicalKind)>,
    /// Names declared with `var` in this level or in a block inside it.
    vars: HashSet<String>,
    is_function: bool,
}

struct Scope {
    levels: Vec<Level>,
}

impl Scope {
    fn new() -> Self {
        Self { levels: vec![Level { lexical: HashMap::default(), vars: HashSet::default(), is_function: true }] }
    }

    fn push(&mut self, is_function: bool) {
        self.levels.push(Level { lexical: HashMap::default(), vars: HashSet::default(), is_function });
    }

    fn enter_block(&mut self) {
        self.push(false);
    }

    fn leave_block(&mut self) {
        self.levels.pop();
    }

    fn enter_function(&mut self) {
        self.push(true);
    }

    fn leave_function(&mut self) {
        self.levels.pop();
    }

    /// The script's or a function body's top level, where function
    /// declarations are var-scoped.
    fn at_function_top(&self) -> bool {
        self.levels.last().is_some_and(|level| level.is_function)
    }

    fn add_lexical(&mut self, name: &str, span: Span, kind: LexicalKind) -> Result<(), Span> {
        let Some(top) = self.levels.last_mut() else {
            return Ok(());
        };
        if top.vars.contains(name) && kind != LexicalKind::CatchParam {
            return Err(span);
        }
        if let Some(&(previous, previous_kind)) = top.lexical.get(name) {
            let repeatable = previous_kind == LexicalKind::PlainFunction && kind == LexicalKind::PlainFunction;
            if !repeatable {
                return Err(previous);
            }
        }
        top.lexical.insert(name.to_string(), (span, kind));
        Ok(())
    }

    /// Declares a `var` from the current level up to its function; false if
    /// a lexical binding of the same name is in the way.
    fn add_var(&mut self, name: &str) -> bool {
        let mut ok = true;
        for level in self.levels.iter_mut().rev() {
            if let Some(&(_, kind)) = level.lexical.get(name)
                && kind != LexicalKind::CatchParam
            {
                ok = false;
            }
            level.vars.insert(name.to_string());
            if level.is_function {
                break;
            }
        }
        ok
    }
}

impl EarlyError {
    pub fn to_diagnostic(&self) -> Diagnostic {
        Diagnostic::error(self.code, self.message.clone(), Some(self.span))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::Parser;

    fn parse_and_check(source: &str) -> Result<(), Vec<EarlyError>> {
        let mut parser = Parser::new(source);
        let script = parser.parse().map_err(|_| vec![])?;
        check(&script)
    }

    #[test]
    fn arrow_parameters_reject_duplicates_and_non_simple_strict_directives() {
        for source in [
            "var f = (a, a) => a;",
            "var f = ({a}, a) => a;",
            "var f = (a = 1, a) => a;",
            "var f = ([a]) => { 'use strict'; };",
            "var f = ({a}) => { 'use strict'; };",
            "var f = (a) => { let a; };",
            "'use strict'; var f = (eval) => eval;",
            "while (true) { var f = () => { break; }; }",
        ] { assert!(parse_and_check(source).is_err(), "{source}"); }
        assert!(parse_and_check("'use strict'; var f = ({a}) => a;").is_ok());
        assert!(parse_and_check("var f = (a) => { 'use strict'; return a; };").is_ok());
    }

    #[test]
    fn check_ok_simple() {
        let r = parse_and_check("function main() { return 1; }");
        assert!(r.is_ok());
    }

    #[test]
    fn check_duplicate_param() {
        let r = parse_and_check("function f() { let x = 1; let x = 2; }");
        assert!(r.is_err());
        let errs = r.unwrap_err();
        assert_eq!(errs.len(), 1);
        assert!(errs[0].message.contains("duplicate"));
    }

    #[test]
    fn check_duplicate_let() {
        let r = parse_and_check("function f() { let x = 1; let x = 2; }");
        assert!(r.is_err());
        let errs = r.unwrap_err();
        assert_eq!(errs.len(), 1);
        assert!(errs[0].message.contains("duplicate"));
    }

    #[test]
    fn check_duplicate_const() {
        let r = parse_and_check("function f() { const x = 1; const x = 2; }");
        assert!(r.is_err());
        let errs = r.unwrap_err();
        assert_eq!(errs.len(), 1);
        assert!(errs[0].message.contains("duplicate"));
    }

    #[test]
    fn check_return_top_level() {
        let r = parse_and_check("return 1;");
        assert!(r.is_err());
        let errs = r.unwrap_err();
        assert_eq!(errs.len(), 1);
        assert!(errs[0].message.contains("illegal return"));
    }

    #[test]
    fn check_let_const_same_scope() {
        let r = parse_and_check("function f() { let x; const x = 1; }");
        assert!(r.is_err());
    }

    #[test]
    fn check_break_outside_loop() {
        let r = parse_and_check("function f() { break; }");
        assert!(r.is_err());
        let errs = r.unwrap_err();
        assert!(errs.iter().any(|e| e.message.contains("illegal break")));
    }

    #[test]
    fn check_continue_outside_loop() {
        let r = parse_and_check("function f() { continue; }");
        assert!(r.is_err());
        let errs = r.unwrap_err();
        assert!(errs.iter().any(|e| e.message.contains("illegal continue")));
    }

    #[test]
    fn check_break_inside_while_ok() {
        let r = parse_and_check("while (true) { break; }");
        assert!(r.is_ok());
    }

    #[test]
    fn check_break_inside_switch_ok() {
        let r = parse_and_check("switch (1) { case 1: break; }");
        assert!(r.is_ok());
    }

    #[test]
    fn check_continue_inside_for_ok() {
        let r = parse_and_check("for (;;) { continue; }");
        assert!(r.is_ok());
    }

    #[test]
    fn a_label_cannot_be_declared_inside_itself() {
        assert!(!parse_and_check("a: { a: 0; }").is_ok());
        assert!(!parse_and_check("a: b: a: 0;").is_ok());
        assert!(parse_and_check("a: { 0; } a: { 0; } a: { b: { function f() { a: 0; } } }").is_ok());
    }

    #[test]
    fn check_break_with_unknown_label() {
        let r = parse_and_check("while (true) { break loop; }");
        assert!(r.is_err());
        let errs = r.unwrap_err();
        assert!(errs.iter().any(|e| e.message.contains("unknown label")));
    }

    #[test]
    fn check_break_with_block_label() {
        assert!(parse_and_check("a: { for (;;) { break a; } }").is_ok());
        assert!(parse_and_check("a: { continue a; }").is_err());
        assert!(parse_and_check("a: {} break a;").is_err());
    }

    #[test]
    fn check_label_identifier_and_function_restrictions() {
        assert!(parse_and_check("await: 1; yield: 1;").is_ok());
        assert!(parse_and_check("'use strict'; yield: 1;").is_err());
        assert!(parse_and_check("'use strict'; y\\u0069eld: 1;").is_err());
        assert!(parse_and_check("a: function* f() {}").is_err());
        assert!(parse_and_check("a: async function f() {}").is_err());
        assert!(parse_and_check("a: function f() {}").is_ok());
        assert!(parse_and_check("if (false) { a: let\n{} }").is_ok());
        assert!(parse_and_check("if (false) { a: let\nx = 1; }").is_ok());
        assert!(parse_and_check("a: let x = 1;").is_err());
    }

    #[test]
    fn check_strict_eval_param() {
        let r = parse_and_check(r#" "use strict"; function f(eval) {} "#);
        assert!(r.is_err());
        let errs = r.unwrap_err();
        assert!(errs.iter().any(|e| e.message.contains("eval")));
    }

    #[test]
    fn check_strict_arguments_let() {
        let r = parse_and_check(r#" "use strict"; let arguments = 1; "#);
        assert!(r.is_err());
        let errs = r.unwrap_err();
        assert!(errs.iter().any(|e| e.message.contains("arguments")));
    }

    #[test]
    fn check_strict_in_function() {
        let r = parse_and_check(r#" function f() { "use strict"; let eval = 1; } "#);
        assert!(r.is_err());
    }

    #[test]
    fn check_non_strict_eval_ok() {
        let r = parse_and_check("function f(eval) { return eval; }");
        assert!(r.is_ok());
    }

    #[test]
    fn check_strict_arguments_assignment() {
        let r = parse_and_check(r#""use strict"; function f() { arguments = 1; }"#);
        assert!(r.is_err());
        let errs = r.unwrap_err();
        assert!(errs.iter().any(|e| e.message.contains("arguments")));
    }

    #[test]
    fn check_strict_eval_update() {
        let r = parse_and_check(r#""use strict"; function f() { eval++; }"#);
        assert!(r.is_err());
        let errs = r.unwrap_err();
        assert!(errs.iter().any(|e| e.message.contains("eval")));
    }

    #[test]
    fn check_for_let_redeclaration_in_separate_loops_ok() {
        let r = parse_and_check("for (let i = 0; i < 1; i++) {} for (let i = 0; i < 1; i++) {}");
        assert!(r.is_ok());
    }

    #[test]
    fn check_for_of_let_redeclaration_in_separate_loops_ok() {
        let r = parse_and_check("for (let ctor of ctors) {} for (let ctor of ctors) {}");
        assert!(r.is_ok());
    }

    #[test]
    fn check_with_not_allowed_in_strict_mode() {
        let r = parse_and_check("'use strict'; with ({}) {}");
        assert!(r.is_err());
        let errs = r.unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.message.contains("'with' is not allowed"))
        );
    }

    #[test]
    fn check_annex_b_if_function_declaration_allowed_in_sloppy_mode() {
        let r = parse_and_check("if (true) function f() {} else function g() {}");
        assert!(r.is_ok());
    }

    #[test]
    fn check_annex_b_if_function_declaration_rejected_in_strict_mode() {
        let r = parse_and_check("'use strict'; if (true) function f() {}");
        assert!(r.is_err());
        let errs = r.unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.message.contains("single-statement context"))
        );
    }

    #[test]
    fn check_annex_b_labeled_function_declaration_allowed_in_sloppy_mode() {
        let r = parse_and_check("label: function f() {}");
        assert!(r.is_ok());
    }

    #[test]
    fn check_annex_b_labeled_function_declaration_rejected_in_strict_mode() {
        let r = parse_and_check("'use strict'; label: function f() {}");
        assert!(r.is_err());
        let errs = r.unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.message.contains("single-statement context"))
        );
    }

    #[test]
    fn legacy_octal_forms_are_errors_in_strict_code_only() {
        for source in [
            "'use strict'; 010;", "'use strict'; 08;", "'use strict'; '\\1';", "'use strict'; '\\08';", "'use strict'; '\\8';",
            "function f() { '\\1'; 'use strict'; }", "function f() { 'use strict'; 09.5; }", "class C { m() { return '\\07'; } }",
            "function f() { 'use strict'; return () => 010; }",
        ] {
            assert!(parse_and_check(source).is_err(), "{source}");
        }
        for source in ["010; 08; '\\1'; '\\8'; '\\0'", "'use strict'; '\\0'; 0; 0.5; 0o7", "function f() { return 010; }"] {
            assert!(parse_and_check(source).is_ok(), "{source}");
        }
    }
}
