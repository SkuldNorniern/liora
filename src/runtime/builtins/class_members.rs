//! Methods and accessors that a class definition puts on its prototype or constructor.

use super::object::object_descriptors;
use super::{BuiltinContext, BuiltinError, native_call};
use crate::runtime::{Heap, Value};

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

/// `(value, this)` at a return of a derived constructor: what the construction gives back,
/// which the return itself checks.
pub fn derived_return(args: &[Value], _: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    let this = args.get(1).cloned().unwrap_or(Value::Undefined);
    Ok(if matches!(value, Value::Undefined) { this } else { value })
}

/// `(function, held)`: the parent constructor that `super(...)` in `function` calls. A bound
/// function is the prototype only as the object that stands for it, so `held` replaces that.
pub fn super_constructor(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let found = super::object::get_prototype_of(&args[..1.min(args.len())], ctx.heap);
    let held = args.get(1).cloned().unwrap_or(Value::Undefined);
    Ok(match (&found, &held) {
        (Value::Object(id), Value::BoundFunction(bound)) if bound.object == *id => held,
        _ => found,
    })
}

/// Where `super.name` looks in a member of `class`: the prototype of its prototype, or of the class itself in a static member.
pub fn super_base(class: &Value, is_static: bool, heap: &mut Heap) -> Value {
    if is_static {
        return match class {
            Value::Function(index) => super::object::function_holder_prototype(heap, false, *index),
            Value::DynamicFunction(index) => super::object::function_holder_prototype(heap, true, *index),
            _ => super::object::get_prototype_of(std::slice::from_ref(class), heap),
        };
    }
    let own = match class {
        Value::Function(index) => heap.get_function_prop(*index, "prototype"),
        Value::DynamicFunction(index) => heap.get_dynamic_function_prop(*index, "prototype"),
        _ => Value::Undefined,
    };
    match own {
        Value::Object(id) => match heap.get_proto(id) {
            Some(parent) => super::object::holder_value(heap, parent),
            None => Value::Null,
        },
        other => super::object::get_prototype_of(&[other], heap),
    }
}

/// `(parent)`: throws unless `super(...)` can construct with it.
pub fn require_constructor(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let parent = args.first().cloned().unwrap_or(Value::Undefined);
    if !super::is_constructor(&parent, ctx.program, ctx.heap) {
        let error = super::error::type_error(&[Value::String("Super constructor is not a constructor".into())], ctx.heap);
        return Err(BuiltinError::Throw(error));
    }
    Ok(Value::Undefined)
}

/// `(succeeded)`: throws when a store through `super` failed in strict code.
pub fn require_store(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let succeeded = args.first().cloned().unwrap_or(Value::Undefined);
    if matches!(succeeded, Value::Bool(false)) {
        let error = super::error::type_error(&[Value::String("Cannot assign to read only property through super".into())], ctx.heap);
        return Err(BuiltinError::Throw(error));
    }
    Ok(succeeded)
}

/// `(made, result)`: what `super()` in an arrow gives `this`.
pub fn bind_super(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let made = args.first().cloned().unwrap_or(Value::Undefined);
    let result = args.get(1).cloned().unwrap_or(Value::Undefined);
    Ok(ctx.heap.bind_super_result(&made, result))
}

/// `(parent)`: what `parent.prototype` is read from; `null` has an object with a `null` prototype.
pub fn heritage_source(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let parent = args.first().cloned().unwrap_or(Value::Undefined);
    if !matches!(parent, Value::Null) {
        return Ok(parent);
    }
    let holder = ctx.heap.alloc_object();
    ctx.heap.set_prop(holder, "prototype", Value::Null);
    Ok(Value::Object(holder))
}

/// `(proto, ctor, parent, parent_proto)`: the chains a class with `extends` has.
pub fn link(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let get = |at: usize| args.get(at).cloned().unwrap_or(Value::Undefined);
    let (proto, ctor, parent, parent_proto) = (get(0), get(1), get(2), get(3));
    if !matches!(parent_proto, Value::Null) && !native_call::is_object(&parent_proto) && !matches!(parent_proto, Value::Function(_) | Value::DynamicFunction(_) | Value::BoundFunction(_)) {
        let error = super::error::type_error(&[Value::String("Class extends value does not have valid prototype property".into())], ctx.heap);
        return Err(BuiltinError::Throw(error));
    }
    super::object::set_prototype_of(&[proto, parent_proto], ctx.heap);
    if !matches!(parent, Value::Null) {
        super::object::set_prototype_of(&[ctor, parent], ctx.heap);
    }
    Ok(Value::Undefined)
}
