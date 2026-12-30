//! `WeakRef` and `FinalizationRegistry`. Nothing is collected while a script
//! runs, so a `WeakRef` always derefs to its target and cleanup callbacks never
//! run; the registry still tracks unregister tokens.
use crate::runtime::JsStr;

use super::{BuiltinContext, BuiltinError, error, is_callable_value, strict_eq};
use crate::runtime::Value;

const TARGET: &str = "__liora_weakref_target__";
const CLEANUP: &str = "__liora_cleanup__";
const TOKENS: &str = "__liora_unregister_tokens__";

fn type_error(ctx: &mut BuiltinContext, message: &str) -> BuiltinError {
    BuiltinError::Throw(error::type_error(&[Value::String(JsStr::from(message.to_string()))], ctx.heap))
}

/// Whether a value can be held weakly: an object or a non-registered symbol.
fn can_be_held_weakly(value: &Value, heap: &crate::runtime::Heap) -> bool {
    if let Value::Symbol(id) = value {
        return heap.symbol_key_for(*id).is_none();
    }
    matches!(
        value,
        Value::Object(_)
            | Value::Array(_)
            | Value::Map(_)
            | Value::Set(_)
            | Value::Date(_)
            | Value::Function(_)
            | Value::DynamicFunction(_)
            | Value::Builtin(_)
            | Value::BoundBuiltin(_, _, _)
            | Value::BoundFunction(_)
            | Value::Generator(_)
            | Value::Promise(_)
    )
}

fn called_with_new(ctx: &mut BuiltinContext, name: &str) -> Result<(), BuiltinError> {
    if ctx.heap.constructing_builtin {
        return Ok(());
    }
    Err(type_error(ctx, &format!("Constructor {name} requires 'new'")))
}

/// A new object inheriting from the named constructor's `prototype`.
fn instance_of(ctx: &mut BuiltinContext, constructor: &str) -> usize {
    let prototype = match ctx.heap.intrinsic(constructor) {
        Value::Object(ctor) => match ctx.heap.get_prop(ctor, "prototype") {
            Value::Object(proto) => Some(proto),
            _ => None,
        },
        _ => None,
    };
    ctx.heap.alloc_object_with_prototype(prototype)
}

/// `new WeakRef(target)`.
pub fn weak_ref_constructor(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    called_with_new(ctx, "WeakRef")?;
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    if !can_be_held_weakly(&target, ctx.heap) {
        return Err(type_error(ctx, "WeakRef: target must be an object"));
    }
    let id = instance_of(ctx, "WeakRef");
    ctx.heap.set_prop(id, TARGET, target);
    Ok(Value::Object(id))
}

/// `WeakRef.prototype.deref()`; `this` is args[0].
pub fn weak_ref_deref(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    match args.first() {
        Some(Value::Object(id)) if ctx.heap.object_has_own_property(*id, TARGET) => Ok(ctx.heap.get_prop(*id, TARGET)),
        _ => Err(type_error(ctx, "WeakRef.prototype.deref called on incompatible receiver")),
    }
}

/// `new FinalizationRegistry(cleanup)`.
pub fn finalization_registry_constructor(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    called_with_new(ctx, "FinalizationRegistry")?;
    let cleanup = args.first().cloned().unwrap_or(Value::Undefined);
    if !is_callable_value(&cleanup, ctx.heap) {
        return Err(type_error(ctx, "FinalizationRegistry: cleanup must be callable"));
    }
    let id = instance_of(ctx, "FinalizationRegistry");
    ctx.heap.set_prop(id, CLEANUP, cleanup);
    let tokens = ctx.heap.alloc_array();
    ctx.heap.set_prop(id, TOKENS, Value::Array(tokens));
    Ok(Value::Object(id))
}

fn registry_id(args: &[Value], ctx: &mut BuiltinContext, method: &str) -> Result<usize, BuiltinError> {
    match args.first() {
        Some(Value::Object(id)) if ctx.heap.object_has_own_property(*id, CLEANUP) => Ok(*id),
        _ => Err(type_error(ctx, &format!("FinalizationRegistry.prototype.{method} called on incompatible receiver"))),
    }
}

/// `register(target, heldValue, unregisterToken)`; returns undefined.
pub fn finalization_registry_register(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let id = registry_id(args, ctx, "register")?;
    let target = args.get(1).cloned().unwrap_or(Value::Undefined);
    let held = args.get(2).cloned().unwrap_or(Value::Undefined);
    let token = args.get(3).cloned().unwrap_or(Value::Undefined);
    if !can_be_held_weakly(&target, ctx.heap) {
        return Err(type_error(ctx, "FinalizationRegistry.prototype.register: target must be an object"));
    }
    if strict_eq(&target, &held) {
        return Err(type_error(ctx, "FinalizationRegistry.prototype.register: target and holdings must not be same"));
    }
    if !matches!(token, Value::Undefined) && !can_be_held_weakly(&token, ctx.heap) {
        return Err(type_error(ctx, "FinalizationRegistry.prototype.register: invalid unregister token"));
    }
    if !matches!(token, Value::Undefined)
        && let Value::Array(list) = ctx.heap.get_prop(id, TOKENS)
    {
        ctx.heap.array_push(list, token);
    }
    Ok(Value::Undefined)
}

/// `unregister(token)`: true when a registration with that token was removed.
pub fn finalization_registry_unregister(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let id = registry_id(args, ctx, "unregister")?;
    let token = args.get(1).cloned().unwrap_or(Value::Undefined);
    if !can_be_held_weakly(&token, ctx.heap) {
        return Err(type_error(ctx, "FinalizationRegistry.prototype.unregister: invalid unregister token"));
    }
    let Value::Array(list) = ctx.heap.get_prop(id, TOKENS) else {
        return Ok(Value::Bool(false));
    };
    let kept: Vec<Value> = ctx
        .heap
        .array_elements(list)
        .unwrap_or(&[])
        .iter()
        .filter(|candidate| !strict_eq(candidate, &token))
        .cloned()
        .collect();
    let removed = kept.len() != ctx.heap.array_elements(list).map_or(0, <[Value]>::len);
    let rebuilt = ctx.heap.alloc_array();
    for value in kept {
        ctx.heap.array_push(rebuilt, value);
    }
    ctx.heap.set_prop(id, TOKENS, Value::Array(rebuilt));
    Ok(Value::Bool(removed))
}

/// Whether `builtin` is the constructor of `WeakRef` or `FinalizationRegistry`.
pub fn owns(builtin: u32) -> bool {
    ["WeakRef", "FinalizationRegistry"].iter().any(|category| super::resolve(category, "constructor") == Some(builtin))
}
