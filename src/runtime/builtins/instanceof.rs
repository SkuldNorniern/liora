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
    ctx.heap.settle_generator_prototype(&value);
    // A script function, and no `Symbol.hasInstance` anywhere: only the prototypes count.
    if matches!(target, Value::Function(_) | Value::DynamicFunction(_))
        && !crate::runtime::heap::property_map::has_instance_used()
        && !is_proxy_object(&value, ctx.heap)
    {
        return Ok(Value::Bool(crate::vm::ops::instanceof_check(&value, &target, ctx.heap)));
    }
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
    // Reading the method may run a getter.
    let asked = target.clone();
    let step = native_call::get_with(asked, "Symbol.hasInstance", ctx.heap, vec![value, target], has_instance, |_, thrown, _| NativeStep::Throw(thrown));
    native_call::run(step, ctx.heap)
}

fn has_instance(state: Vec<Value>, method: Value, heap: &mut crate::runtime::Heap) -> NativeStep {
    let [value, target] = <[Value; 2]>::try_from(state).unwrap_or_else(|_| unreachable!("instanceof holds two values"));
    if !matches!(method, Value::Undefined | Value::Null) {
        if !is_callable_value(&method, heap) {
            return NativeStep::Throw(super::error::type_error(&[Value::String("Symbol.hasInstance is not callable".into())], heap));
        }
        return NativeStep::call_with(method, target, vec![value], Vec::new(), |_, answer, _| NativeStep::Done(answer));
    }
    if is_proxy_object(&value, heap) {
        let constructor = if let Value::BoundFunction(bound) = &target { bound.target.clone() } else { target };
        let prototype = crate::vm::props::resolve_get_prop(&constructor, "prototype", None, heap);
        return on_chain(value, prototype);
    }
    NativeStep::Done(Value::Bool(crate::vm::ops::instanceof_check(&value, &target, heap)))
}

/// Whether `prototype` is on the chain of the proxy `value`, whose traps may run script.
pub(super) fn on_chain(value: Value, prototype: Value) -> NativeStep {
    NativeStep::call_with(
        Value::Builtin(super::resolve("Object", "getPrototypeOf").unwrap_or_default()),
        Value::Undefined,
        vec![value],
        vec![prototype],
        |state, parent, heap| {
            let prototype = state.into_iter().next().unwrap_or(Value::Undefined);
            if matches!(parent, Value::Null | Value::Undefined) {
                NativeStep::Done(Value::Bool(false))
            } else if super::object::same_value(&parent, &prototype) {
                NativeStep::Done(Value::Bool(true))
            } else if is_proxy_object(&parent, heap) {
                on_chain(parent, prototype)
            } else {
                NativeStep::Done(super::object::is_prototype_of(&[prototype, parent], heap))
            }
        },
    )
}
