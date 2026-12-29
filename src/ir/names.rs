//! Names of functions defined under computed keys, which are only known when the code runs.

use super::*;

/// Whether the expression is a function or class that takes its name from where it is written.
pub(super) fn is_anonymous_function(expression: &Expression) -> bool {
    match expression {
        Expression::FunctionExpr(function) => function.name.is_none() || function.inferred_name && function.is_method,
        Expression::ArrowFunction(arrow) => arrow.name.is_none(),
        Expression::ClassExpr(class) => class.name.is_none(),
        _ => false,
    }
}

/// With `[.., key, function]` on the stack, names the function after the key and leaves both.
pub(super) fn name_function(prefix: &str, span: Span, ctx: &mut LowerCtx<'_>) {
    let function = alloc_slot(ctx);
    op(ctx, HirOp::StoreLocal { id: function, span });
    op(ctx, HirOp::Dup { span });
    op(ctx, HirOp::LoadLocal { id: function, span });
    op(ctx, HirOp::Swap { span });
    op(ctx, HirOp::LoadConst { value: HirConst::String(prefix.to_string()), span });
    op(ctx, HirOp::CallBuiltin { builtin: b("Object", "setFunctionName"), argc: 3, span });
}

/// With the value on the stack, names it after the key the expression reads.
pub(super) fn name_by_key(key: &Expression, prefix: &str, span: Span, ctx: &mut LowerCtx<'_>) -> Result<(), LowerError> {
    compile_expression(key, ctx)?;
    op(ctx, HirOp::Swap { span });
    name_function(prefix, span, ctx);
    op(ctx, HirOp::Swap { span });
    op(ctx, HirOp::Pop { span });
    Ok(())
}

/// Marks the call that stands for naming its first argument after the key its second one reads.
const NAME_BY_KEY: NodeId = NodeId(u32::MAX - 3);

/// `value`, named after the key `key` reads once it runs.
pub(super) fn named_by_key(value: Box<Expression>, key: &Expression, span: Span) -> Box<Expression> {
    let callee = Expression::Identifier(IdentifierExpr { id: NAME_BY_KEY, span, name: "name".to_string() });
    Box::new(Expression::Call(CallExpr {
        id: NodeId(u32::MAX),
        span,
        callee: Box::new(callee),
        args: vec![CallArg::Expr(*value), CallArg::Expr(key.clone())],
        optional: false,
    }))
}

pub(super) fn names_by_key(call: &CallExpr) -> bool {
    matches!(call.callee.as_ref(), Expression::Identifier(callee) if callee.id == NAME_BY_KEY)
}

pub(super) fn compile_named_by_key(call: &CallExpr, ctx: &mut LowerCtx<'_>) -> Result<(), LowerError> {
    let (Some(CallArg::Expr(value)), Some(CallArg::Expr(key))) = (call.args.first(), call.args.get(1)) else { return Ok(()) };
    compile_expression(value, ctx)?;
    name_by_key(key, "", call.span, ctx)
}
