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

/// `(value, this)` at a return of a derived constructor: what the construction gives back.
pub fn derived_return(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    let this = args.get(1).cloned().unwrap_or(Value::Undefined);
    if native_call::is_object(&value) {
        return Ok(value);
    }
    if !matches!(value, Value::Undefined) {
        let error = super::error::type_error(&[Value::String("Derived constructors may only return object or undefined".into())], ctx.heap);
        return Err(BuiltinError::Throw(error));
    }
    if matches!(this, Value::Uninit) {
        let error = super::error::reference_error(&[Value::String("Must call super constructor in derived class before accessing 'this' or returning from derived constructor".into())], ctx.heap);
        return Err(BuiltinError::Throw(error));
    }
    Ok(this)
}

/// `(this)` after the parent constructor returned: `super()` may run once.
pub fn super_once(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    if matches!(args.first(), Some(Value::Uninit)) {
        return Ok(Value::Undefined);
    }
    let error = super::error::reference_error(&[Value::String("Super constructor may only be called once".into())], ctx.heap);
    Err(BuiltinError::Throw(error))
}

/// `(made, result)`: what `super()` in an arrow gives `this`.
pub fn bind_super(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let made = args.first().cloned().unwrap_or(Value::Undefined);
    let result = args.get(1).cloned().unwrap_or(Value::Undefined);
    Ok(ctx.heap.bind_super_result(&made, result))
}
