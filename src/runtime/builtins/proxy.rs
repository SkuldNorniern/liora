use crate::runtime::JsStr;
use crate::runtime::builtins::internal;
use crate::runtime::{Heap, Value};

use super::{BuiltinContext, BuiltinError, to_prop_key_with_heap};

fn is_callable(value: &Value) -> bool {
    matches!(
        value,
        Value::Function(_)
            | Value::DynamicFunction(_)
            | Value::Builtin(_)
            | Value::BoundBuiltin(_, _, _)
            | Value::BoundFunction(_)
    )
}

fn proxy_parts(target: &Value, heap: &Heap) -> Option<(Value, Value)> {
    let Value::Object(proxy_object_id) = target else {
        return None;
    };
    if !heap.is_proxy_object(*proxy_object_id) {
        return None;
    }
    let proxy_target = heap
        .proxy_target_value(*proxy_object_id)
        .unwrap_or(Value::Undefined);
    let proxy_handler = heap
        .proxy_handler_value(*proxy_object_id)
        .unwrap_or(Value::Undefined);
    Some((proxy_target, proxy_handler))
}

pub(crate) fn ordinary_has(target: &Value, key: &str, heap: &Heap) -> bool {
    match target {
        Value::Object(id) => heap.object_has_property(*id, key),
        Value::Array(id) => heap.array_has_property(*id, key),
        Value::Function(function_index) => {
            heap.function_has_own_property(*function_index, key)
                || matches!(key, "call" | "apply" | "bind")
        }
        Value::Builtin(id) => {
            (key == "length" || key == "name") && !heap.builtin_prop_deleted(*id, key)
        }
        _ => false,
    }
}

fn ordinary_get(target: &Value, key: &str, heap: &Heap) -> Value {
    match target {
        Value::Object(id) => heap.get_prop(*id, key),
        Value::Array(id) => heap.get_array_prop(*id, key),
        Value::Function(function_index) => {
            let own = heap.get_function_prop(*function_index, key);
            if !matches!(own, Value::Undefined) {
                own
            } else {
                match key {
                    "call" => Value::Builtin(
                        crate::runtime::builtins::resolve("Function", "call")
                            .expect("Function.call builtin"),
                    ),
                    "apply" => Value::Builtin(
                        crate::runtime::builtins::resolve("Function", "apply")
                            .expect("Function.apply builtin"),
                    ),
                    "bind" => Value::Builtin(
                        crate::runtime::builtins::resolve("Function", "bind")
                            .expect("Function.bind builtin"),
                    ),
                    _ => Value::Undefined,
                }
            }
        }
        _ => Value::Undefined,
    }
}

pub(crate) fn ordinary_set(target: &Value, key: &str, value: Value, heap: &mut Heap) -> bool {
    match target {
        Value::Object(id) => {
            heap.set_prop(*id, key, value);
            true
        }
        Value::Array(id) => {
            heap.set_array_prop(*id, key, value);
            true
        }
        Value::Function(function_index) => {
            heap.set_function_prop(*function_index, key, value);
            true
        }
        _ => false,
    }
}

pub fn create(args: &[Value], heap: &mut Heap) -> Value {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    let handler = args.get(1).cloned().unwrap_or(Value::Undefined);
    let callable = is_callable(&target);
    let proxy_object_id = heap.alloc_proxy_object(target, handler);
    if callable {
        // Called with the proxy and the receiver first (see `apply_call`).
        let call = Value::Builtin(crate::runtime::builtins::resolve("Proxy", "applyCall").expect("Proxy.applyCall builtin"));
        heap.set_prop(proxy_object_id, "__call__", call);
    }
    Value::Object(proxy_object_id)
}

pub fn has(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    ensure_live(&target, ctx, "has")?;
    let key_value = args.get(1).cloned().unwrap_or(Value::Undefined);
    let key = to_prop_key_with_heap(&key_value, ctx.heap);
    if let Some((proxy_target, proxy_handler)) = proxy_parts(&target, ctx.heap)
        && let Value::Object(handler_object_id) = proxy_handler.clone()
    {
        let trap = ctx.heap.get_prop(handler_object_id, "has");
        if is_callable(&trap) {
            return Err(BuiltinError::Invoke {
                callee: trap,
                this_arg: proxy_handler,
                args: vec![proxy_target, key_value],
                new_object: None,
            });
        }
    }
    Ok(Value::Bool(ordinary_has(&target, &key, ctx.heap)))
}

pub fn get(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    ensure_live(&target, ctx, "get")?;
    let key_value = args.get(1).cloned().unwrap_or(Value::Undefined);
    let key = to_prop_key_with_heap(&key_value, ctx.heap);
    let receiver = args.get(2).cloned().unwrap_or_else(|| target.clone());
    if let Some((proxy_target, proxy_handler)) = proxy_parts(&target, ctx.heap)
        && let Value::Object(handler_object_id) = proxy_handler.clone()
    {
        let trap = ctx.heap.get_prop(handler_object_id, "get");
        if is_callable(&trap) {
            return Err(BuiltinError::Invoke {
                callee: trap,
                this_arg: proxy_handler,
                args: vec![proxy_target, key_value, receiver],
                new_object: None,
            });
        }
    }
    // An accessor on the object or its prototype chain runs its getter with
    // the receiver as `this`; a plain slot read would miss it.
    if let Value::Object(id) = &target
        && let Some(getter) = ctx.heap.host_getter(*id, &key).or_else(|| ctx.heap.accessor_getter(*id, &key)).filter(|g| !matches!(g, Value::Undefined))
    {
        return Err(BuiltinError::Invoke {
            callee: getter,
            this_arg: receiver,
            args: Vec::new(),
            new_object: None,
        });
    }
    Ok(ordinary_get(&target, &key, ctx.heap))
}

pub fn set(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    ensure_live(&target, ctx, "set")?;
    let key_value = args.get(1).cloned().unwrap_or(Value::Undefined);
    let key = to_prop_key_with_heap(&key_value, ctx.heap);
    let value = args.get(2).cloned().unwrap_or(Value::Undefined);
    let receiver = args.get(3).cloned().unwrap_or_else(|| target.clone());
    if let Some((proxy_target, proxy_handler)) = proxy_parts(&target, ctx.heap)
        && let Value::Object(handler_object_id) = proxy_handler.clone()
    {
        let trap = ctx.heap.get_prop(handler_object_id, "set");
        if is_callable(&trap) {
            return Err(BuiltinError::Invoke {
                callee: trap,
                this_arg: proxy_handler,
                args: vec![proxy_target, key_value, value, receiver],
                new_object: None,
            });
        }
    }
    Ok(Value::Bool(ordinary_set(&target, &key, value, ctx.heap)))
}

pub fn get_own_property_descriptor(
    args: &[Value],
    ctx: &mut BuiltinContext,
) -> Result<Value, BuiltinError> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    let key_value = args.get(1).cloned().unwrap_or(Value::Undefined);
    let key = to_prop_key_with_heap(&key_value, ctx.heap);
    if let Some((proxy_target, proxy_handler)) = proxy_parts(&target, ctx.heap)
        && let Value::Object(handler_object_id) = proxy_handler.clone()
    {
        let trap = ctx
            .heap
            .get_prop(handler_object_id, "getOwnPropertyDescriptor");
        if is_callable(&trap) {
            return Err(BuiltinError::Invoke {
                callee: trap,
                this_arg: proxy_handler,
                args: vec![proxy_target, key_value],
                new_object: None,
            });
        }
    }
    Ok(super::object::get_own_property_descriptor(
        &[target, Value::String(JsStr::from(key))],
        ctx.heap,
    ))
}

pub fn define_property(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    let key_value = args.get(1).cloned().unwrap_or(Value::Undefined);
    let key = to_prop_key_with_heap(&key_value, ctx.heap);
    let descriptor = args.get(2).cloned().unwrap_or(Value::Undefined);
    if let Some((proxy_target, proxy_handler)) = proxy_parts(&target, ctx.heap)
        && let Value::Object(handler_object_id) = proxy_handler.clone()
    {
        let trap = ctx.heap.get_prop(handler_object_id, "defineProperty");
        if is_callable(&trap) {
            return Err(BuiltinError::Invoke {
                callee: trap,
                this_arg: proxy_handler,
                args: vec![proxy_target, key_value, descriptor],
                new_object: None,
            });
        }
    }
    let _ = super::object::define_property(&[target, Value::String(JsStr::from(key)), descriptor], ctx.heap);
    Ok(Value::Bool(true))
}

pub fn is_proxy_object(value: &Value, heap: &Heap) -> bool {
    let Value::Object(object_id) = value else {
        return false;
    };
    internal::is_proxy_object(heap, *object_id)
}

pub fn is_proxy(args: &[Value], heap: &mut Heap) -> Value {
    Value::Bool(
        args.first()
            .is_some_and(|value| is_proxy_object(value, heap)),
    )
}

/// Whether the proxy has been revoked (its handler is null).
fn is_revoked(target: &Value, heap: &Heap) -> bool {
    matches!(target, Value::Object(id) if heap.is_proxy_object(*id) && matches!(heap.proxy_handler_value(*id), Some(Value::Null)))
}

/// A TypeError when `target` is a revoked proxy and `operation` runs on it.
fn ensure_live(target: &Value, ctx: &mut BuiltinContext, operation: &str) -> Result<(), BuiltinError> {
    if is_revoked(target, ctx.heap) {
        let message = format!("Cannot perform '{operation}' on a proxy that has been revoked");
        return Err(BuiltinError::Throw(super::error::type_error(&[Value::String(JsStr::from(message))], ctx.heap)));
    }
    Ok(())
}

/// `Proxy.revocable(target, handler)`: `{ proxy, revoke }`.
pub fn revocable(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let proxy = create(args, ctx.heap);
    let Value::Object(proxy_id) = proxy else {
        return Ok(Value::Undefined);
    };
    let revoke = Value::BoundBuiltin(
        crate::runtime::builtins::resolve("Proxy", "revoke").expect("Proxy.revoke builtin"),
        Box::new(Value::Object(proxy_id)),
        false,
    );
    let out = ctx.heap.alloc_object();
    ctx.heap.set_prop(out, "proxy", Value::Object(proxy_id));
    ctx.heap.set_prop(out, "revoke", revoke);
    Ok(Value::Object(out))
}

/// The function a revocable proxy's `revoke` runs: drops the handler and target.
pub fn revoke(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    if let Some(Value::Object(proxy_id)) = args.first() {
        ctx.heap.set_prop(*proxy_id, internal::PROXY_HANDLER_VALUE, Value::Null);
        ctx.heap.set_prop(*proxy_id, internal::PROXY_TARGET_VALUE, Value::Null);
    }
    Ok(Value::Undefined)
}

/// Calling a proxy whose target is a function: the `apply` trap, else the target.
pub fn apply_call(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    // Called as `__call__` with the proxy, the receiver, then the call arguments.
    let Some(Value::Object(proxy_id)) = args.first() else {
        return Ok(Value::Undefined);
    };
    let proxy = Value::Object(*proxy_id);
    ensure_live(&proxy, ctx, "apply")?;
    let (proxy_target, proxy_handler) = proxy_parts(&proxy, ctx.heap).unwrap_or((Value::Undefined, Value::Undefined));
    let this_arg = args.get(1).cloned().unwrap_or(Value::Undefined);
    let call_args: Vec<Value> = args.iter().skip(2).cloned().collect();
    if let Value::Object(handler_id) = proxy_handler.clone() {
        let trap = ctx.heap.get_prop(handler_id, "apply");
        if is_callable(&trap) {
            let array = ctx.heap.alloc_array();
            for value in &call_args {
                ctx.heap.array_push(array, value.clone());
            }
            return Err(BuiltinError::Invoke {
                callee: trap,
                this_arg: proxy_handler,
                args: vec![proxy_target, this_arg, Value::Array(array)],
                new_object: None,
            });
        }
    }
    Err(BuiltinError::Invoke {
        callee: proxy_target,
        this_arg,
        args: call_args,
        new_object: None,
    })
}

/// Runs an object operation on `args[0]`, routing through the proxy trap `trap`
/// when `args[0]` is a proxy: the trap gets the target and the other arguments;
/// without a trap the operation runs on the target.
pub(crate) fn trapped_call(
    args: &[Value],
    ctx: &mut BuiltinContext,
    trap: &str,
    operation: &dyn Fn(&[Value], &mut BuiltinContext) -> Result<Value, BuiltinError>,
) -> Result<Value, BuiltinError> {
    let Some(Value::Object(proxy_id)) = args.first() else {
        return operation(args, ctx);
    };
    let proxy_id = *proxy_id;
    if !ctx.heap.is_proxy_object(proxy_id) {
        return operation(args, ctx);
    }
    let target = ctx.heap.proxy_target_value(proxy_id).unwrap_or(Value::Undefined);
    match ctx.heap.proxy_handler_value(proxy_id) {
        Some(Value::Null) => {
            let message = format!("Cannot perform '{trap}' on a proxy that has been revoked");
            Err(BuiltinError::Throw(super::error::type_error(&[Value::String(JsStr::from(message))], ctx.heap)))
        }
        Some(handler @ Value::Object(handler_id)) => {
            let callee = ctx.heap.get_prop(handler_id, trap);
            if is_callable(&callee) {
                let mut trap_args = vec![target];
                trap_args.extend(args[1..].iter().cloned());
                return Err(BuiltinError::Invoke { callee, this_arg: handler, args: trap_args, new_object: None });
            }
            forward_to_target(args, target, ctx, trap, operation)
        }
        _ => forward_to_target(args, target, ctx, trap, operation),
    }
}

fn forward_to_target(
    args: &[Value],
    target: Value,
    ctx: &mut BuiltinContext,
    trap: &str,
    operation: &dyn Fn(&[Value], &mut BuiltinContext) -> Result<Value, BuiltinError>,
) -> Result<Value, BuiltinError> {
    let mut forwarded = args.to_vec();
    forwarded[0] = target;
    trapped_call(&forwarded, ctx, trap, operation)
}

/// `Object.keys` / `Object.getOwnPropertyNames` / `Reflect.ownKeys` on a proxy.
pub fn own_keys_trapped(args: &[Value], ctx: &mut BuiltinContext, operation: &dyn Fn(&[Value], &mut BuiltinContext) -> Result<Value, BuiltinError>) -> Result<Value, BuiltinError> {
    trapped_call(args, ctx, "ownKeys", operation)
}

/// `Object.getOwnPropertyDescriptor` and the `Reflect` one.
pub fn own_descriptor(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    trapped_call(args, ctx, "getOwnPropertyDescriptor", &|a, c| Ok(super::object::get_own_property_descriptor(a, c.heap)))
}

pub fn object_keys(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    trapped_call(args, ctx, "ownKeys", &|a, c| Ok(super::object::keys(a, c.heap)))
}

pub fn object_get_own_property_names(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    trapped_call(args, ctx, "ownKeys", &|a, c| Ok(super::object::get_own_property_names(a, c.heap)))
}

pub fn object_get_prototype_of(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    trapped_call(args, ctx, "getPrototypeOf", &|a, c| Ok(super::object::get_prototype_of(a, c.heap)))
}

pub fn object_set_prototype_of(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    trapped_call(args, ctx, "setPrototypeOf", &|a, c| Ok(super::object::set_prototype_of(a, c.heap)))
}

pub fn object_is_extensible(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    trapped_call(args, ctx, "isExtensible", &|a, c| Ok(super::object::is_extensible(a, c.heap)))
}

pub fn object_prevent_extensions(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    trapped_call(args, ctx, "preventExtensions", &|a, c| Ok(super::object::prevent_extensions(a, c.heap)))
}

pub fn reflect_own_keys(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    trapped_call(args, ctx, "ownKeys", &|a, c| super::reflect::reflect_own_keys(a, c))
}

pub fn reflect_set_prototype_of(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    trapped_call(args, ctx, "setPrototypeOf", &|a, c| super::reflect::reflect_set_prototype_of(a, c))
}

pub fn reflect_delete_property(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    trapped_call(args, ctx, "deleteProperty", &|a, c| super::reflect::reflect_delete_property(a, c))
}
