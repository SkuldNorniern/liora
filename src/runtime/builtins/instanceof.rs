//! The `instanceof` operator. Lowered as `instanceofOp(value, target)` and
//! then coerced to a boolean: a `Symbol.hasInstance` method is invoked, and
//! otherwise the prototype-chain check runs.
use crate::runtime::JsStr;

use super::error;
use super::native_call::{self, NativeStep};
use super::proxy::is_proxy_object;
use super::{BuiltinContext, BuiltinError, is_callable_value};
use crate::runtime::Value;

fn type_error(ctx: &mut BuiltinContext, message: &str) -> BuiltinError {
    BuiltinError::Throw(error::type_error(&[Value::String(JsStr::from(message.to_string()))], ctx.heap))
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
            | Value::BoundFunction(_)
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
    if is_proxy_object(&value, ctx.heap) {
        let constructor = if let Value::BoundFunction(bound) = &target { bound.target.clone() } else { target };
        let prototype = crate::vm::props::resolve_get_prop(&constructor, "prototype", None, ctx.heap);
        return native_call::run(on_chain(value, prototype), ctx.heap);
    }
    Ok(Value::Bool(crate::vm::ops::instanceof_check(&value, &target, ctx.heap)))
}

/// Whether `prototype` is on the chain of the proxy `value`, whose traps may run script.
pub(super) fn on_chain(value: Value, prototype: Value) -> NativeStep {
    NativeStep::Call {
        callee: Value::Builtin(super::resolve("Object", "getPrototypeOf").unwrap_or_default()),
        this_arg: Value::Undefined,
        args: vec![value],
        then: Box::new(move |parent, heap| {
            if matches!(parent, Value::Null | Value::Undefined) {
                NativeStep::Done(Value::Bool(false))
            } else if super::object::same_value(&parent, &prototype) {
                NativeStep::Done(Value::Bool(true))
            } else if is_proxy_object(&parent, heap) {
                on_chain(parent, prototype)
            } else {
                NativeStep::Done(super::object::is_prototype_of(&[prototype, parent], heap))
            }
        }),
    }
}
