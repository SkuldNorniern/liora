//! Methods and accessors that a class definition puts on its prototype or constructor.

use super::object::object_descriptors;
use super::{BuiltinContext, BuiltinError, native_call};
use crate::runtime::Value;

fn define(ctx: &mut BuiltinContext, target: Value, key: &Value, fields: &[(&str, Value)]) -> Result<Value, BuiltinError> {
    let descriptor = ctx.heap.alloc_object();
    for (name, value) in fields {
        ctx.heap.set_prop(descriptor, name, value.clone());
    }
    ctx.heap.set_prop(descriptor, "enumerable", Value::Bool(false));
    ctx.heap.set_prop(descriptor, "configurable", Value::Bool(true));
    let key = super::to_prop_key_with_heap(key, ctx.heap);
    let step = object_descriptors::define_property_step(target, key, Value::Object(descriptor), false, ctx.heap);
    native_call::run(step, ctx.heap)?;
    Ok(Value::Undefined)
}

/// `(target, key, function)`: a method, which is writable and not enumerable.
pub fn method(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    let key = args.get(1).cloned().unwrap_or(Value::Undefined);
    let function = args.get(2).cloned().unwrap_or(Value::Undefined);
    define(ctx, target, &key, &[("value", function), ("writable", Value::Bool(true))])
}

/// `(target, key, function, is_getter)`: one half of an accessor.
pub fn accessor(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    let key = args.get(1).cloned().unwrap_or(Value::Undefined);
    let function = args.get(2).cloned().unwrap_or(Value::Undefined);
    let half = if matches!(args.get(3), Some(Value::Bool(true))) { "get" } else { "set" };
    define(ctx, target, &key, &[(half, function)])
}
