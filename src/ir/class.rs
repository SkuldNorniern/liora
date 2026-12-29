//! Private names in lowered code: each class evaluation makes a key for every private name it
//! declares and keeps it in a variable named like the name, so the code of the class and of
//! the classes nested in it read the key from there.

use super::*;

pub(super) fn is_private(name: &str) -> bool {
    name.starts_with("__liora_#")
}

/// The variable that holds what `name` stands for: scoped names are told apart by an `@`.
fn variable(name: &str) -> String {
    name.replace('@', "~")
}

/// Pushes the key of the private name written as `name`.
pub(super) fn push_key(name: &str, span: Span, ctx: &mut LowerCtx<'_>) -> Result<(), LowerError> {
    compile_expression(&Expression::Identifier(IdentifierExpr { id: NodeId(u32::MAX), span, name: variable(name) }), ctx)
}

/// With `[object, key]` on the stack, throws unless the private name may be used on the object
/// as `mode` says (0 to read, 1 to write); leaves both.
pub(super) fn check(mode: i64, span: Span, ctx: &mut LowerCtx<'_>) {
    let key = alloc_slot(ctx);
    op(ctx, HirOp::StoreLocal { id: key, span });
    op(ctx, HirOp::Dup { span });
    op(ctx, HirOp::LoadLocal { id: key, span });
    op(ctx, HirOp::LoadConst { value: HirConst::Int(mode), span });
    op(ctx, HirOp::CallBuiltin { builtin: b("Private", "check"), argc: 3, span });
    op(ctx, HirOp::Pop { span });
    op(ctx, HirOp::LoadLocal { id: key, span });
}

/// `[object]` becomes `[object, key]`, checked for reading.
pub(super) fn read_key(name: &str, span: Span, ctx: &mut LowerCtx<'_>) -> Result<(), LowerError> {
    push_key(name, span, ctx)?;
    check(0, span, ctx);
    Ok(())
}

/// `[object, value]` becomes `[value]` after the object's private name is set.
pub(super) fn write_value(name: &str, span: Span, ctx: &mut LowerCtx<'_>) -> Result<(), LowerError> {
    let value = alloc_slot(ctx);
    op(ctx, HirOp::StoreLocal { id: value, span });
    push_key(name, span, ctx)?;
    check(1, span, ctx);
    op(ctx, HirOp::LoadLocal { id: value, span });
    op(ctx, HirOp::SetPropDyn { span });
    Ok(())
}

/// `#name in object`.
pub(super) fn compile_in(name: &str, object: &Expression, span: Span, ctx: &mut LowerCtx<'_>) -> Result<(), LowerError> {
    compile_expression(object, ctx)?;
    push_key(name, span, ctx)?;
    op(ctx, HirOp::LoadConst { value: HirConst::Int(2), span });
    op(ctx, HirOp::CallBuiltin { builtin: b("Private", "check"), argc: 3, span });
    Ok(())
}

/// What a private name of a class is, as its key's last letter tells.
pub(super) fn private_kinds(body: &ClassBody) -> Vec<(String, char)> {
    let mut kinds: Vec<(String, char)> = Vec::new();
    for member in &body.members {
        let ClassMemberKey::PrivateIdent(name) = &member.key else { continue };
        let kind = match member.kind {
            ClassMemberKind::Method(_) => 'm',
            ClassMemberKind::Get(_) | ClassMemberKind::Set(_) => 'a',
            ClassMemberKind::Field(_) => 'f',
        };
        if !kinds.iter().any(|(own, _)| own == name) {
            kinds.push((name.clone(), kind));
        }
    }
    kinds
}

/// Binds a variable named `name` in the current scope to the value on the stack.
pub(super) fn bind_hidden(name: &str, span: Span, ctx: &mut LowerCtx<'_>) {
    let slot = alloc_slot(ctx);
    let name = variable(name);
    if ctx.allow_function_captures {
        ctx.locals.bind_scoped(&name, slot);
    } else {
        ctx.locals.bind_plain(&name, slot);
    }
    renew_bindings(&[slot], span, ctx);
    op(ctx, HirOp::StoreLocal { id: slot, span });
}

/// Makes the keys of the private names `kinds`, in a scope of their own.
pub(super) fn declare_names(kinds: &[(String, char)], span: Span, ctx: &mut LowerCtx<'_>) {
    ctx.locals.push_scope();
    for (name, kind) in kinds {
        op(ctx, HirOp::LoadConst { value: HirConst::String(name.clone()), span });
        op(ctx, HirOp::LoadConst { value: HirConst::String(kind.to_string()), span });
        op(ctx, HirOp::CallBuiltin { builtin: b("Private", "newName"), argc: 2, span });
        bind_hidden(name, span, ctx);
    }
}

fn part_name(key: &str, kind: &ClassMemberKind) -> String {
    let letter = match kind {
        ClassMemberKind::Get(_) => 'g',
        ClassMemberKind::Set(_) => 's',
        _ => 'm',
    };
    format!("{key}/{letter}")
}

/// Compiles the private methods and accessors of the class, each once, into variables.
pub(super) fn compile_private_methods(body: &ClassBody, span: Span, ctx: &mut LowerCtx<'_>) -> Result<(), LowerError> {
    for member in &body.members {
        let ClassMemberKey::PrivateIdent(key) = &member.key else { continue };
        let (ClassMemberKind::Method(function) | ClassMemberKind::Get(function) | ClassMemberKind::Set(function)) = &member.kind else { continue };
        ctx.next_static_home = member.is_static;
        compile_function_expr(function, ctx)?;
        bind_hidden(&part_name(key, &member.kind), span, ctx);
    }
    Ok(())
}

/// The names of the variables holding the method, getter and setter of private name `key`.
fn method_parts(body: &ClassBody, key: &str, is_static: bool) -> [String; 3] {
    let mut parts = [String::new(), String::new(), String::new()];
    for member in &body.members {
        if member.is_static != is_static || !matches!(&member.key, ClassMemberKey::PrivateIdent(own) if own == key) {
            continue;
        }
        let at = match member.kind {
            ClassMemberKind::Method(_) => 0,
            ClassMemberKind::Get(_) => 1,
            ClassMemberKind::Set(_) => 2,
            ClassMemberKind::Field(_) => continue,
        };
        parts[at] = part_name(key, &member.kind);
    }
    parts
}

/// The private names with methods or accessors, with the variables that hold them.
pub(super) fn method_names(body: &ClassBody, is_static: bool) -> Vec<(String, [String; 3])> {
    let mut seen: Vec<(String, [String; 3])> = Vec::new();
    for member in &body.members {
        let ClassMemberKey::PrivateIdent(key) = &member.key else { continue };
        if member.is_static != is_static || matches!(member.kind, ClassMemberKind::Field(_)) || seen.iter().any(|(own, _)| own == key) {
            continue;
        }
        seen.push((key.clone(), method_parts(body, key, is_static)));
    }
    seen
}

const MARKER: NodeId = NodeId(u32::MAX - 4);

/// A call that stands for adding something to `this`; `what` says what and the arguments are
/// what it needs: see `compile_marker`.
pub(super) fn marker(what: &str, args: Vec<Expression>, span: Span) -> Statement {
    let callee = Expression::Identifier(IdentifierExpr { id: MARKER, span, name: what.to_string() });
    Statement::Expression(ExpressionStmt {
        id: NodeId(u32::MAX),
        span,
        expression: Box::new(Expression::Call(CallExpr {
            id: NodeId(u32::MAX),
            span,
            callee: Box::new(callee),
            args: args.into_iter().map(CallArg::Expr).collect(),
            optional: false,
        })),
    })
}

/// A read of the variable `name`, or of nothing when the name is empty.
pub(super) fn var(name: &str, span: Span) -> Expression {
    if name.is_empty() {
        return Expression::Literal(LiteralExpr { id: NodeId(u32::MAX), span, value: LiteralValue::Null, legacy_octal: false });
    }
    Expression::Identifier(IdentifierExpr { id: NodeId(u32::MAX), span, name: variable(name) })
}

pub(super) fn text(value: &str, span: Span) -> Expression {
    Expression::Literal(LiteralExpr { id: NodeId(u32::MAX), span, value: LiteralValue::String(value.to_string()), legacy_octal: false })
}

pub(super) fn is_marker(call: &CallExpr) -> bool {
    matches!(call.callee.as_ref(), Expression::Identifier(callee) if callee.id == MARKER)
}

fn argument(call: &CallExpr, at: usize) -> Option<&Expression> {
    match call.args.get(at) {
        Some(CallArg::Expr(expression)) => Some(expression),
        _ => None,
    }
}

/// `this` takes a private method, a field or a computed field, as the marker call says.
/// A field's initializer runs with `new.target` undefined, for the arrows and direct evals in it too.
fn in_field_value(ctx: &mut LowerCtx<'_>, span: Span, value: Option<&Expression>, compile: impl FnOnce(&mut LowerCtx<'_>) -> Result<(), LowerError>) -> Result<(), LowerError> {
    let shadowed = ctx.locals.contains_key(super::NEW_TARGET_NAME);
    let may_eval = !matches!(value, Some(Expression::Literal(_)));
    if shadowed || may_eval {
        ctx.locals.push_scope();
    }
    if shadowed {
        let slot = alloc_slot(ctx);
        op(ctx, HirOp::LoadConst { value: HirConst::Undefined, span });
        op(ctx, HirOp::StoreLocal { id: slot, span });
        ctx.locals.bind_scoped(super::NEW_TARGET_NAME, slot);
    }
    if may_eval {
        let slot = alloc_slot(ctx);
        op(ctx, HirOp::LoadConst { value: HirConst::Bool(true), span });
        op(ctx, HirOp::StoreLocal { id: slot, span });
        ctx.locals.bind_scoped(super::FIELD_VALUE_NAME, slot);
    }
    let was = std::mem::replace(&mut ctx.in_field_value, true);
    let result = compile(ctx);
    ctx.in_field_value = was;
    if shadowed || may_eval {
        ctx.locals.pop_scope();
    }
    result
}

pub(super) fn compile_marker(call: &CallExpr, ctx: &mut LowerCtx<'_>) -> Result<(), LowerError> {
    let span = call.span;
    let Expression::Identifier(callee) = call.callee.as_ref() else { return Ok(()) };
    let compile_arg = |at: usize, ctx: &mut LowerCtx<'_>| -> Result<(), LowerError> {
        match argument(call, at) {
            None => op(ctx, HirOp::LoadConst { value: HirConst::Undefined, span }),
            Some(expression) => compile_expression(expression, ctx)?,
        }
        Ok(())
    };
    match callee.name.as_str() {
        "methods" => {
            emit_this(ctx, span)?;
            compile_arg(0, ctx)?;
            for at in 1..4 {
                match argument(call, at) {
                    Some(Expression::Literal(LiteralExpr { value: LiteralValue::Null, .. })) | None => op(ctx, HirOp::LoadConst { value: HirConst::Undefined, span }),
                    Some(expression) => compile_expression(expression, ctx)?,
                }
            }
            op(ctx, HirOp::CallBuiltin { builtin: b("Private", "addMethod"), argc: 5, span });
        }
        "private" => {
            emit_this(ctx, span)?;
            compile_arg(0, ctx)?;
            in_field_value(ctx, span, argument(call, 1), |ctx| compile_arg(1, ctx))?;
            op(ctx, HirOp::CallBuiltin { builtin: b("Private", "addField"), argc: 3, span });
        }
        "field" => {
            in_field_value(ctx, span, argument(call, 1), |ctx| compile_arg(1, ctx))?;
            let key = match argument(call, 0) {
                Some(Expression::Literal(LiteralExpr { value: LiteralValue::String(name), .. })) => name.clone(),
                _ => String::new(),
            };
            emit_this(ctx, span)?;
            op(ctx, HirOp::DefineNext { span });
            op(ctx, HirOp::SetProp { key, span });
        }
        _ => {
            emit_this(ctx, span)?;
            compile_arg(0, ctx)?;
            in_field_value(ctx, span, argument(call, 1), |ctx| compile_arg(1, ctx))?;
            op(ctx, HirOp::DefineNext { span });
            op(ctx, HirOp::SetPropDyn { span });
        }
    }
    Ok(())
}
