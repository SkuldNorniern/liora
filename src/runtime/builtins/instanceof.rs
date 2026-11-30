//! The `instanceof` operator. Lowered as `instanceofOp(value, target)` and
//! then coerced to a boolean: a `Symbol.hasInstance` method is invoked, and
//! otherwise the prototype-chain check runs.

use super::error;
use super::{BuiltinContext, BuiltinError, is_callable_value};
use crate::runtime::Value;

fn type_error(ctx: &mut BuiltinContext, message: &str) -> BuiltinError {
    BuiltinError::Throw(error::type_error(&[Value::String(message.to_string())], ctx.heap))
}

pub fn instanceof_op(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    let target = args.get(1).cloned().unwrap_or(Value::Undefined);
    let is_object = matches!(
        target,
        Value::Object(_)
            | Value::Array(_)
            | Value::Map(_)
            | Value::Set(_)
            | Value::Date(_)
            | Value::Promise(_)
            | Value::Function(_)
            | Value::DynamicFunction(_)
            | Value::Builtin(_)
            | Value::BoundBuiltin(_, _, _)
            | Value::BoundFunction(_, _, _)
            | Value::Generator(_)
    );
    if !is_object {
        return Err(type_error(ctx, "Right-hand side of 'instanceof' is not an object"));
    }
    let method = crate::vm::props::resolve_get_prop(&target, "Symbol.hasInstance", None, ctx.heap);
    if !matches!(method, Value::Undefined | Value::Null) {
        if !is_callable_value(&method, ctx.heap) {
            return Err(type_error(ctx, "Symbol.hasInstance is not callable"));
        }
        return Err(BuiltinError::Invoke {
            callee: method,
            this_arg: target,
            args: vec![value],
            new_object: None,
        });
    }
    if !is_callable_value(&target, ctx.heap) {
        return Err(type_error(ctx, "Right-hand side of 'instanceof' is not callable"));
    }
    Ok(Value::Bool(crate::vm::ops::instanceof_check(&value, &target, ctx.heap)))
}
