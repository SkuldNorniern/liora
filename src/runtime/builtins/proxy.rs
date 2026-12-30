use crate::runtime::JsStr;
use crate::runtime::builtins::internal;
use crate::runtime::{Heap, Value};

use super::{BuiltinContext, BuiltinError, native_call, to_prop_key_with_heap};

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

/// `GetMethod(handler, name)`: no trap for undefined or null, a TypeError for anything else that is not callable.
/// A handler that is a proxy answers through a builtin that reads the trap with its own `get`.
pub(crate) fn get_trap(heap: &mut Heap, handler: usize, name: &str) -> Result<Option<Value>, BuiltinError> {
    if heap.is_proxy_object(handler) {
        return Ok(Some(through_handler(heap, handler, name)));
    }
    let trap = heap.get_prop(handler, name);
    match trap {
        Value::Undefined | Value::Null => Ok(None),
        trap if super::is_callable_value(&trap, heap) => Ok(Some(trap)),
        _ => Err(BuiltinError::Throw(bad_trap(heap, name))),
    }
}

fn bad_trap(heap: &mut Heap, name: &str) -> Value {
    super::error::type_error(&[Value::String(JsStr::from(format!("proxy handler's {name} trap is not a function")))], heap)
}

/// The callee that stands for a trap of a handler that is a proxy.
pub(crate) fn through_handler(heap: &mut Heap, handler: usize, name: &str) -> Value {
    let pair = heap.alloc_array();
    heap.array_push(pair, Value::Object(handler));
    heap.array_push(pair, Value::String(JsStr::from(name.to_string())));
    let through = crate::runtime::builtins::resolve("Proxy", "throughHandler").expect("Proxy.throughHandler builtin");
    Value::BoundBuiltin(false, through, Box::new(Value::Array(pair)))
}

/// Reads the trap from the handler proxy, then runs it, or the same operation on the target when there is none.
pub fn through_handler_call(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let Some(Value::Array(pair)) = args.first() else {
        return Ok(Value::Undefined);
    };
    let handler = ctx.heap.get_array_prop(*pair, "0");
    let name = ctx.heap.get_array_prop(*pair, "1");
    let name_text = match &name {
        Value::String(text) => text.to_string(),
        _ => String::new(),
    };
    let rest: Vec<Value> = args[1..].to_vec();
    let read = crate::runtime::builtins::resolve("Reflect", "get").expect("Reflect.get builtin");
    let step = native_call::NativeStep::Call {
        callee: Value::Builtin(read),
        this_arg: Value::Undefined,
        args: vec![handler.clone(), name],
        then: Box::new(move |trap, heap| match trap {
            Value::Undefined | Value::Null => match crate::runtime::builtins::resolve("Reflect", &name_text) {
                Some(forward) => native_call::NativeStep::Call { callee: Value::Builtin(forward), this_arg: Value::Undefined, args: rest, then: Box::new(|answer, _| native_call::NativeStep::Done(answer)) },
                None => native_call::NativeStep::Done(Value::Undefined),
            },
            trap if super::is_callable_value(&trap, heap) => native_call::NativeStep::Call { callee: trap, this_arg: handler, args: rest, then: Box::new(|answer, _| native_call::NativeStep::Done(answer)) },
            _ => native_call::NativeStep::Throw(bad_trap(heap, &name_text)),
        }),
    };
    native_call::run(step, ctx.heap)
}

fn is_object_like(value: &Value) -> bool {
    !matches!(value, Value::Undefined | Value::Null | Value::Bool(_) | Value::Int(_) | Value::Number(_) | Value::String(_) | Value::Symbol(_) | Value::BigInt(_))
}

pub(crate) fn ordinary_has(target: &Value, key: &str, heap: &Heap) -> bool {
    match target {
        Value::Object(id) => heap.object_has_property(*id, key),
        Value::Array(id) => heap.array_has_property(*id, key),
        other if is_object_like(other) => crate::vm::ops::in_check(&Value::String(JsStr::from(key.to_string())), other, heap).unwrap_or(false),
        _ => false,
    }
}

/// `[[Delete]]` of an ordinary object, array or function: false when the property is not configurable.
pub(crate) fn ordinary_delete(target: &Value, key: &str, heap: &mut Heap) -> bool {
    match target {
        Value::Object(id) => {
            heap.getprop_cache.borrow_mut().invalidate(*id, false, key);
            if heap.deletion_allowed(*id, key) {
                heap.delete_prop(*id, key);
                true
            } else {
                false
            }
        }
        Value::Array(id) => {
            heap.getprop_cache.borrow_mut().invalidate(*id, true, key);
            heap.delete_array_prop(*id, key)
        }
        Value::Function(index) => {
            if key == "prototype" {
                heap.ensure_function_prototype(*index);
            }
            heap.delete_function_prop(*index, key)
        }
        Value::DynamicFunction(index) => {
            if key == "prototype" {
                heap.ensure_dynamic_function_prototype(*index);
            }
            let deleted = heap.delete_dynamic_function_prop(*index, key);
            if deleted && let Some(id) = heap.function_object(true, *index) {
                heap.delete_js_accessor(id, key);
            }
            deleted
        }
        Value::String(text) => key != "length" && !key.parse::<usize>().is_ok_and(|index| index < text.units() && index.to_string() == key),
        Value::Builtin(id) | Value::BoundBuiltin(_, id, _) if matches!(target, Value::Builtin(_)) || super::is_anonymous_function(*id) => {
            if key == "length" || key == "name" {
                if super::is_thrower(*id) {
                    return false;
                }
                heap.delete_builtin_prop(*id, key);
            }
            true
        }
        other => match heap.exotic_object(other) {
            Some(id) if heap.deletion_allowed(id, key) => {
                heap.delete_prop(id, key);
                true
            }
            Some(_) => false,
            None => true,
        },
    }
}

fn ordinary_get(target: &Value, key: &str, heap: &Heap) -> Value {
    match target {
        Value::Object(id) => heap.get_prop(*id, key),
        Value::Array(id) => heap.get_array_prop(*id, key),
        other if is_object_like(other) => crate::vm::props::resolve_get_prop(other, key, None, heap),
        _ => Value::Undefined,
    }
}

/// A canonical numeric key set on an object that inherits from a typed array goes nowhere.
fn inherits_typed_element(id: usize, key: &str, heap: &Heap) -> bool {
    if heap.typed_view(id).is_some() || crate::runtime::heap::buffers::numeric_key(key).is_none() {
        return false;
    }
    let mut current = heap.get_proto(id);
    while let Some(proto) = current {
        if heap.typed_view(proto).is_some() {
            return true;
        }
        current = heap.get_proto(proto);
    }
    false
}

pub(crate) fn ordinary_set(target: &Value, key: &str, value: Value, heap: &mut Heap) -> bool {
    match target {
        Value::Object(id) => {
            if inherits_typed_element(*id, key, heap) {
                return true;
            }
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

pub fn create_checked(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    if !ctx.heap.constructing_builtin {
        return Err(BuiltinError::Throw(super::error::type_error(&[Value::String(JsStr::from("Constructor Proxy requires 'new'".to_string()))], ctx.heap)));
    }
    validate_arguments(args, ctx.heap)?;
    let constructor = super::is_constructor(&args[0], ctx.program, ctx.heap);
    let proxy = create(args, ctx.heap);
    mark_constructor(&proxy, constructor, ctx.heap);
    Ok(proxy)
}

fn mark_constructor(proxy: &Value, constructor: bool, heap: &mut Heap) {
    if constructor && let Value::Object(id) = proxy {
        heap.set_prop(*id, internal::PROXY_CONSTRUCTOR_MARKER, Value::Bool(true));
    }
}

/// The object behind the proxies that pass `[[Get]]` through: the first that is not a proxy or has a `get` trap.
pub(crate) fn behind_plain_proxies(value: &Value, heap: &Heap) -> Value {
    let mut current = value.clone();
    while let Value::Object(id) = current
        && heap.is_proxy_object(id)
        && let Some(Value::Object(handler)) = heap.proxy_handler_value(id)
        && !heap.is_proxy_object(handler)
        && matches!(heap.get_prop(handler, "get"), Value::Undefined | Value::Null)
        && let Some(target) = heap.proxy_target_value(id)
    {
        current = target;
    }
    current
}

pub(crate) fn is_constructor_proxy(id: usize, heap: &Heap) -> bool {
    heap.is_proxy_object(id) && matches!(heap.get_prop(id, internal::PROXY_CONSTRUCTOR_MARKER), Value::Bool(true))
}

/// `[[Construct]]` of a proxy: the `construct` trap, else the target constructed with the same new target.
pub(crate) fn construct(proxy_id: usize, args: Vec<Value>, new_target: Value, ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let mut proxy_id = proxy_id;
    // Proxies without the trap pass the call on: a loop, since a page may nest any number.
    let (target, handler_id, trap) = loop {
        let target = ctx.heap.proxy_target_value(proxy_id).unwrap_or(Value::Undefined);
        let Some(Value::Object(handler_id)) = ctx.heap.proxy_handler_value(proxy_id) else {
            let message = "Cannot perform 'construct' on a proxy that has been revoked".to_string();
            return Err(BuiltinError::Throw(super::error::type_error(&[Value::String(JsStr::from(message))], ctx.heap)));
        };
        let trap = get_trap(ctx.heap, handler_id, "construct")?;
        match &target {
            Value::Object(inner) if trap.is_none() && ctx.heap.is_proxy_object(*inner) => proxy_id = *inner,
            _ => break (target, handler_id, trap),
        }
    };
    let list = ctx.heap.alloc_array();
    for value in &args {
        ctx.heap.array_push(list, value.clone());
    }
    let list = Value::Array(list);
    let Some(trap) = trap else {
        return super::reflect::reflect_construct(&[target, list, new_target], ctx);
    };
    let step = native_call::NativeStep::call_with(trap, Value::Object(handler_id), vec![target, list, new_target], Vec::new(), |_, result, heap| {
        if native_call::is_object(&result) {
            native_call::NativeStep::Done(result)
        } else {
            native_call::NativeStep::Throw(super::error::type_error(&[Value::String(JsStr::from("'construct' on proxy: trap returned non-object"))], heap))
        }
    });
    native_call::run(step, ctx.heap)
}

fn validate_arguments(args: &[Value], heap: &mut Heap) -> Result<(), BuiltinError> {
    if args.iter().take(2).all(native_call::is_object) && args.len() >= 2 {
        return Ok(());
    }
    Err(BuiltinError::Throw(super::error::type_error(&[Value::String(JsStr::from("Cannot create proxy with a non-object as target or handler".to_string()))], heap)))
}

pub fn create(args: &[Value], heap: &mut Heap) -> Value {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    let handler = args.get(1).cloned().unwrap_or(Value::Undefined);
    let callable = super::is_callable_value(&target, heap);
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
    if proxy_parts(&target, ctx.heap).is_some() {
        return super::reflect::reflect_has(args, ctx);
    }
    let key = to_prop_key_with_heap(args.get(1).unwrap_or(&Value::Undefined), ctx.heap);
    Ok(Value::Bool(ordinary_has(&target, &key, ctx.heap)))
}

pub fn get(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    if proxy_parts(&target, ctx.heap).is_some() {
        return super::reflect::reflect_get(args, ctx);
    }
    let key = to_prop_key_with_heap(args.get(1).unwrap_or(&Value::Undefined), ctx.heap);
    let receiver = args.get(2).cloned().unwrap_or_else(|| target.clone());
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
    if proxy_parts(&target, ctx.heap).is_some() {
        return super::reflect::reflect_set(args, ctx);
    }
    let key = to_prop_key_with_heap(args.get(1).unwrap_or(&Value::Undefined), ctx.heap);
    let value = args.get(2).cloned().unwrap_or(Value::Undefined);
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
        if let Some(trap) = get_trap(ctx.heap, handler_object_id, "getOwnPropertyDescriptor")? {
            return Err(BuiltinError::Invoke {
                callee: trap,
                this_arg: proxy_handler,
                args: vec![proxy_target, key_value],
                new_object: None,
            });
        }
    }
    Ok(super::object::get_own_property_descriptor(
        &[target, Value::String(JsStr::from_carrier(&key))],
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
        if let Some(trap) = get_trap(ctx.heap, handler_object_id, "defineProperty")? {
            return Err(BuiltinError::Invoke {
                callee: trap,
                this_arg: proxy_handler,
                args: vec![proxy_target, key_value, descriptor],
                new_object: None,
            });
        }
    }
    let _ = super::object::define_property(&[target, Value::String(JsStr::from_carrier(&key)), descriptor], ctx.heap);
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

/// `homeOf(newTarget, prototype)`: the intrinsic `prototype` as the realm of `newTarget` has it.
pub fn home_of(args: &[Value], heap: &mut Heap) -> Value {
    let [new_target, Value::Object(prototype)] = args else { return Value::Undefined };
    let to = heap.function_realm(new_target);
    Value::Object(heap.counterpart(*prototype, heap.realm.number, to))
}

/// Whether the value is the `Array` constructor of another realm.
pub fn is_foreign_array(args: &[Value], heap: &mut Heap) -> Value {
    let Some(constructor) = args.first().filter(|_| heap.has_realms()) else { return Value::Bool(false) };
    let realm = heap.function_realm(constructor);
    Value::Bool(realm != heap.realm.number && *constructor == heap.intrinsic_of(realm, "Array"))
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
    validate_arguments(args, ctx.heap)?;
    let constructor = super::is_constructor(&args[0], ctx.program, ctx.heap);
    let proxy = create(args, ctx.heap);
    mark_constructor(&proxy, constructor, ctx.heap);
    let Value::Object(proxy_id) = proxy else {
        return Ok(Value::Undefined);
    };
    let revoke = Value::BoundBuiltin(
        false,
        crate::runtime::builtins::resolve("Proxy", "revoke").expect("Proxy.revoke builtin"),
        Box::new(Value::Object(proxy_id)),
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

/// `Reflect.defineProperty` of a proxy once its descriptor has been read.
pub fn define_trapped(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    trapped_call(args, ctx, "defineProperty", &|a, c| super::reflect::reflect_define_property(a, c))
}

/// `Reflect.set` that throws a TypeError when the store is refused, as strict code does.
pub fn strict_set(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let set = crate::runtime::builtins::resolve("Reflect", "set").expect("Reflect.set builtin");
    let key = args.get(1).map(|key| to_prop_key_with_heap(key, ctx.heap)).unwrap_or_default();
    let step = native_call::NativeStep::Call {
        callee: Value::Builtin(set),
        this_arg: Value::Undefined,
        args: args.to_vec(),
        then: Box::new(move |answer, heap| {
            if is_truthy_value(&answer) {
                native_call::NativeStep::Done(answer)
            } else {
                native_call::NativeStep::Throw(super::error::type_error(&[Value::String(JsStr::from(format!("'set' on proxy: trap returned falsish for property '{key}'")))], heap))
            }
        }),
    };
    native_call::run(step, ctx.heap)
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
        if let Some(trap) = get_trap(ctx.heap, handler_id, "apply")? {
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
/// when `args[0]` is a proxy: the trap gets the target and the other arguments and its answer is
/// checked against the target; without a trap the operation runs on the target.
pub(crate) fn trapped_call(
    args: &[Value],
    ctx: &mut BuiltinContext,
    trap: &str,
    operation: &dyn Fn(&[Value], &mut BuiltinContext) -> Result<Value, BuiltinError>,
) -> Result<Value, BuiltinError> {
    trapped(args, ctx, trap, None, operation)
}

type Finish = fn(Value, &Value, &str, &mut Heap) -> native_call::NativeStep;

/// A trap call that waits for its answer to be checked against the target.
struct Trapped {
    name: String,
    args: Vec<Value>,
    finish: Option<(Finish, Value)>,
}

impl native_call::Turns for Trapped {
    fn turn(self: Box<Self>, result: Value, heap: &mut Heap) -> native_call::NativeStep {
        match super::proxy_invariants::check(&self.name, &self.args, result, heap) {
            native_call::NativeStep::Done(answer) => match self.finish {
                Some((finish, outer)) => finish(answer, &outer, &self.name, heap),
                None => native_call::NativeStep::Done(answer),
            },
            other => other,
        }
    }

    fn held(&self, out: &mut Vec<Value>) -> bool {
        out.extend(self.args.iter().cloned());
        out.extend(self.finish.iter().map(|(_, outer)| outer.clone()));
        true
    }
}

fn trapped(
    args: &[Value],
    ctx: &mut BuiltinContext,
    trap: &str,
    finish: Option<(Finish, Value)>,
    operation: &dyn Fn(&[Value], &mut BuiltinContext) -> Result<Value, BuiltinError>,
) -> Result<Value, BuiltinError> {
    let mut args = std::borrow::Cow::Borrowed(args);
    // Proxies without the trap pass the operation on: a loop, since a page may nest any number.
    while let Some(Value::Object(proxy_id)) = args.first()
        && ctx.heap.is_proxy_object(*proxy_id)
    {
        let proxy_id = *proxy_id;
        let target = ctx.heap.proxy_target_value(proxy_id).unwrap_or(Value::Undefined);
        let handler = ctx.heap.proxy_handler_value(proxy_id);
        if matches!(handler, Some(Value::Null)) {
            let message = format!("Cannot perform '{trap}' on a proxy that has been revoked");
            return Err(BuiltinError::Throw(super::error::type_error(&[Value::String(JsStr::from(message))], ctx.heap)));
        }
        if let Some(handler @ Value::Object(handler_id)) = handler
            && let Some(callee) = get_trap(ctx.heap, handler_id, trap)?
        {
            let mut trap_args = vec![target];
            trap_args.extend(args[1..].iter().cloned());
            let step = native_call::NativeStep::Repeat {
                callee,
                this_arg: handler,
                args: trap_args.clone(),
                then: Box::new(Trapped { name: trap.to_string(), args: trap_args, finish }),
            };
            return native_call::run(step, ctx.heap);
        }
        args.to_mut()[0] = target;
    }
    operation(&args, ctx)
}

/// `Object.keys` / `Object.getOwnPropertyNames` / `Reflect.ownKeys` on a proxy.
pub fn own_keys_trapped(args: &[Value], ctx: &mut BuiltinContext, operation: &dyn Fn(&[Value], &mut BuiltinContext) -> Result<Value, BuiltinError>) -> Result<Value, BuiltinError> {
    trapped_call(args, ctx, "ownKeys", operation)
}

/// `Object.getOwnPropertyDescriptor` and the `Reflect` one.
pub fn own_descriptor(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    if let [target, key] = args
        && native_call::is_object(key)
        && let Some(itself) = super::resolve("Object", "getOwnPropertyDescriptor")
    {
        let step = native_call::to_primitive_with(key.clone(), native_call::Hint::String, ctx.heap, vec![target.clone(), Value::Builtin(itself)], |state, primitive, heap| {
            let [target, callee] = <[Value; 2]>::try_from(state).unwrap_or_else(|_| unreachable!("two values are held"));
            let key = if matches!(primitive, Value::Symbol(_)) { primitive } else { Value::String(JsStr::from(super::to_prop_key_with_heap(&primitive, heap))) };
            native_call::NativeStep::Call { callee, this_arg: Value::Undefined, args: vec![target, key], then: Box::new(|descriptor, _| native_call::NativeStep::Done(descriptor)) }
        });
        return native_call::run(step, ctx.heap);
    }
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

/// How a boolean-returning trap's result reads: `Reflect` gives the boolean, `Object` gives the
/// object or throws a TypeError for false.
#[derive(Clone, Copy)]
enum Outcome {
    Boolean,
    ObjectOrThrow,
}

/// `trapped_call` for the traps that answer success or failure.
fn trapped_status(
    args: &[Value],
    ctx: &mut BuiltinContext,
    trap: &'static str,
    outcome: Outcome,
    operation: &dyn Fn(&[Value], &mut BuiltinContext) -> Result<Value, BuiltinError>,
) -> Result<Value, BuiltinError> {
    let proxy = args.first().cloned().unwrap_or(Value::Undefined);
    let finish: Finish = match outcome {
        Outcome::Boolean => |answer, _, _, _| native_call::NativeStep::Done(answer),
        Outcome::ObjectOrThrow => |answer, proxy, trap, heap| {
            if is_truthy_value(&answer) {
                native_call::NativeStep::Done(proxy.clone())
            } else {
                native_call::NativeStep::Throw(super::error::type_error(&[Value::String(JsStr::from(format!("'{trap}' on proxy: trap returned falsish")))], heap))
            }
        },
    };
    trapped(args, ctx, trap, Some((finish, proxy)), operation)
}

fn is_truthy_value(value: &Value) -> bool {
    crate::vm::ops::is_truthy(value)
}

pub(crate) fn reflect_prevent_extensions_trapped(
    args: &[Value],
    ctx: &mut BuiltinContext,
    operation: &dyn Fn(&[Value], &mut BuiltinContext) -> Result<Value, BuiltinError>,
) -> Result<Value, BuiltinError> {
    trapped_status(args, ctx, "preventExtensions", Outcome::Boolean, operation)
}

pub fn object_set_prototype_of(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    trapped_status(args, ctx, "setPrototypeOf", Outcome::ObjectOrThrow, &|a, c| super::object::set_prototype_of_checked(a, c))
}

pub fn object_is_extensible(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    trapped_call(args, ctx, "isExtensible", &|a, c| Ok(super::object::is_extensible(a, c.heap)))
}

pub fn object_prevent_extensions(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    trapped_status(args, ctx, "preventExtensions", Outcome::ObjectOrThrow, &|a, c| {
        if super::object::typed_array_variable_length(a.first(), c.heap) {
            return Err(super::object::variable_length_error(c.heap));
        }
        Ok(super::object::prevent_extensions(a, c.heap))
    })
}

pub fn reflect_own_keys(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    trapped_call(args, ctx, "ownKeys", &|a, c| super::reflect::reflect_own_keys(a, c))
}

pub fn reflect_set_prototype_of(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    trapped_status(args, ctx, "setPrototypeOf", Outcome::Boolean, &|a, c| super::reflect::reflect_set_prototype_of(a, c))
}

pub fn reflect_delete_property(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    trapped_call(args, ctx, "deleteProperty", &|a, c| super::reflect::reflect_delete_property(a, c))
}

#[cfg(test)]
mod tests {
    #[test]
    fn forwarded_writes_and_deletes_keep_read_only_function_properties() {
        let result = crate::driver::Driver::run_to_string(
            "function main() {
                const f = function () {}, inner = new Proxy(f, {}), outer = new Proxy(inner, { set: undefined });
                const tried = run => { try { run(); return 'fine'; } catch (e) { return e.name; } };
                let called = 'fine';
                try { Proxy({}, {}); } catch (e) { called = e.name; }
                return [Reflect.set(f, 'length', 2), Reflect.set(outer, 'length', 2), f.length, Reflect.deleteProperty(inner, 'prototype'),
                    tried(() => { 'use strict'; delete inner.prototype; }), tried(() => { 'use strict'; outer.name = 'x'; }), called].join();
            }",
        );
        assert_eq!(result.unwrap(), "false,false,0,false,TypeError,TypeError,TypeError");
    }

    #[test]
    fn set_prototype_of_checks_a_proxy_target_through_its_traps() {
        let result = crate::driver::Driver::run_to_string(
            "function main() {
                const calls = [], proto = {};
                const target = new Proxy(Object.create(proto), { isExtensible() { calls.push('extensible'); return false; }, getPrototypeOf() { calls.push('prototype'); return proto; } });
                Object.preventExtensions(target);
                const proxy = new Proxy(target, { setPrototypeOf() { calls.push('trap'); return true; } });
                calls.length = 0;
                const done = Reflect.setPrototypeOf(proxy, proto);
                const thrower = new Proxy(new Proxy({}, { isExtensible() { throw new RangeError('x'); } }), { setPrototypeOf() { return true; } });
                let caught = 'none';
                try { Object.setPrototypeOf(thrower, {}); } catch (e) { caught = e.name; }
                return [done, calls.join('>'), caught].join();
            }",
        );
        assert_eq!(result.unwrap(), "true,trap>extensible>prototype,RangeError");
    }

    #[test]
    fn any_number_of_nested_proxies_and_any_claimed_length_are_handled() {
        let result = crate::driver::Driver::run_to_string(
            "function main() {
                let object = {}, made = function () { this.own = 5; };
                for (let i = 0; i < 20000; i++) { object = new Proxy(object, {}); made = new Proxy(made, {}); }
                const tried = run => { try { run(); return 'fine'; } catch (e) { return e.name; } };
                const long = new Proxy({}, { ownKeys() { return { length: 1e15 }; } });
                return [Object.keys(object).length, object instanceof Object, Object.isExtensible(object), new made().own,
                    tried(() => Object.keys(long)), tried(() => Reflect.construct(Array, { length: 1e15 }))].join();
            }",
        );
        assert_eq!(result.unwrap(), "0,true,true,5,RangeError,RangeError");
    }

    #[test]
    fn strict_code_throws_when_a_trap_refuses_and_sloppy_code_does_not() {
        let result = crate::driver::Driver::run(
            "function main() { const p = new Proxy({}, { set() { return false; }, deleteProperty() { return false; } }); let r = 0; p.x = 1; r += 1; if (delete p.x === false) r += 2; (function () { 'use strict'; try { p.x = 1; } catch (e) { if (e instanceof TypeError) r += 4; } try { delete p.x; } catch (e) { if (e instanceof TypeError) r += 8; } })(); const ok = new Proxy({}, { set() { return true; }, deleteProperty() { return true; } }); (function () { 'use strict'; ok.y = 1; delete ok.y; r += 16; })(); return r; }",
        )
        .expect("run");
        assert_eq!(result, 31);
    }

    #[test]
    fn prototype_and_extensibility_traps_report_success_as_the_api_does() {
        let result = crate::driver::Driver::run(
            "function main() { const p = new Proxy({}, { setPrototypeOf(t, v) { return v === null; }, preventExtensions() { return false; } }); let r = 0; if (Reflect.setPrototypeOf(p, null) === true) r += 1; if (Reflect.setPrototypeOf(p, {}) === false) r += 2; if (Object.setPrototypeOf(p, null) === p) r += 4; try { Object.setPrototypeOf(p, {}); } catch (e) { if (e instanceof TypeError) r += 8; } if (Reflect.preventExtensions(p) === false) r += 16; try { Object.preventExtensions(p); } catch (e) { if (e instanceof TypeError) r += 32; } return r; }",
        )
        .expect("run");
        assert_eq!(result, 63);
    }

    #[test]
    fn traps_answers_are_checked_and_trap_lookup_rejects_non_callables() {
        let result = crate::driver::Driver::run(
            "function main() { let r = 0; const t = {}; Object.defineProperty(t, 'k', { value: 1, configurable: false }); const p = new Proxy(t, { has() { return false; }, get() { return 2; }, deleteProperty() { return true; } }); try { 'k' in p; } catch (e) { if (e instanceof TypeError) r += 1; } try { p.k; } catch (e) { if (e instanceof TypeError) r += 2; } try { delete p.k; } catch (e) { if (e instanceof TypeError) r += 4; } const bad = new Proxy({}, { get: 5 }); try { bad.x; } catch (e) { if (e instanceof TypeError) r += 8; } const none = new Proxy({ x: 9 }, { get: null }); if (none.x === 9) r += 16; return r; }",
        )
        .expect("run");
        assert_eq!(result, 31);
    }

    #[test]
    fn proxies_construct_through_trap_or_target_with_new_target() {
        let result = crate::driver::Driver::run(
            "function main() { let r = 0; class Foo { constructor(a) { this.a = a; } } const P = new Proxy(new Proxy(Foo, {}), { construct: null }); const f = new P(1); if (f instanceof Foo && f.a === 1) r += 1; class Bar extends Foo {} const b = Reflect.construct(P, [2], Bar); if (b instanceof Bar && b.a === 2) r += 2; const Q = new Proxy(function () {}, { construct() { return 1; } }); try { new Q(); } catch (e) { if (e instanceof TypeError) r += 4; } if (Reflect.construct(Array, [1, 2, 3]).length === 3) r += 8; try { new Proxy({}, {})(); } catch (e) { if (e instanceof TypeError) r += 16; } return r; }",
        )
        .expect("run");
        assert_eq!(result, 31);
    }

    #[test]
    fn handler_that_is_a_proxy_is_read_with_its_own_get_trap() {
        let result = crate::driver::Driver::run_to_string(
            "function main() {
                const log = [];
                const handler = new Proxy({ has() { return true; } }, { get(t, k) { log.push(String(k)); return t[k]; } });
                const p = new Proxy({ a: 1 }, handler);
                const seen = ['x' in p, p.a, delete p.a, Object.keys(p).length];
                const f = new Proxy(function () { return 3; }, handler);
                return seen.join() + '|' + log.join() + '|' + f();
            }",
        );
        assert_eq!(result.unwrap(), "true,1,true,0|has,get,deleteProperty,ownKeys|3");
    }

    #[test]
    fn set_without_trap_defines_through_proxy_receiver() {
        let result = crate::driver::Driver::run_to_string(
            "function main() {
                const log = [];
                const p = new Proxy({}, { getOwnPropertyDescriptor(t, k) { log.push('gopd:' + k); return Reflect.getOwnPropertyDescriptor(t, k); }, defineProperty(t, k, d) { log.push('define:' + k); return Reflect.defineProperty(t, k, d); } });
                p.a = 1;
                const q = new Proxy({}, {});
                q.b = 2;
                return log.join() + '|' + p.a + q.b;
            }",
        );
        assert_eq!(result.unwrap(), "gopd:a,define:a|12");
    }

    #[test]
    fn strict_store_refused_through_proxy_receiver_throws() {
        let result = crate::driver::Driver::run_to_string(
            "function main() {
                const y = new Proxy({}, { getOwnPropertyDescriptor() { return { configurable: true, get() {} }; } });
                let r = '';
                try { (function () { 'use strict'; y.a = 1; })(); r += 'no'; } catch (e) { r += e.name; }
                (function () { y.a = 1; r += ',sloppy'; })();
                return r;
            }",
        );
        assert_eq!(result.unwrap(), "TypeError,sloppy");
    }

    #[test]
    fn instanceof_reads_prototype_of_function_proxy_through_get_trap() {
        let result = crate::driver::Driver::run_to_string(
            "function main() { const seen = []; function fun() {} const p = new Proxy(fun, { get(t, k) { seen.push(String(k)); return t[k]; } }); return [new fun() instanceof p, seen.join()].join('|'); }",
        );
        assert_eq!(result.unwrap(), "true|Symbol(Symbol.hasInstance),prototype");
    }

    #[test]
    fn set_with_proxy_receiver_revoked_by_trap_lookup_throws() {
        let result = crate::driver::Driver::run_to_string(
            "function main() { const { proxy, revoke } = Proxy.revocable({}, new Proxy({}, { get() { revoke(); } })); try { proxy.a = 0; return 'no'; } catch (e) { return e.name; } }",
        );
        assert_eq!(result.unwrap(), "TypeError");
    }

    #[test]
    fn define_property_trap_gets_fresh_descriptor_in_specification_order() {
        let result = crate::driver::Driver::run_to_string(
            "function main() { let seen = ''; const p = new Proxy({}, { defineProperty(t, k, d) { seen = Object.getOwnPropertyNames(d).join(); return true; } }); Object.defineProperty(p, 'x', { configurable: true, set() {} }); return seen; }",
        );
        assert_eq!(result.unwrap(), "set,configurable");
    }

    #[test]
    fn descriptor_that_is_a_proxy_is_read_with_has_and_get_traps() {
        let result = crate::driver::Driver::run_to_string(
            "function main() { const log = []; const d = new Proxy({ value: 1 }, { has(t, k) { log.push('has ' + k); return k in t; }, get(t, k) { log.push('get ' + k); return t[k]; } }); const o = {}; Object.defineProperty(o, 'a', d); return o.a + '|' + log.join(); }",
        );
        assert_eq!(result.unwrap(), "1|has enumerable,has configurable,has value,get value,has writable,has get,has set");
    }

    #[test]
    fn strict_set_refused_throws_and_plain_set_stores() {
        let result = crate::driver::Driver::run_to_string(
            "function main() { const t = {}; const p = new Proxy(t, {}); (function () { 'use strict'; p.a = 5; })(); const f = Object.freeze({}); const q = new Proxy(f, {}); let r = 'no'; try { (function () { 'use strict'; q.a = 1; })(); } catch (e) { r = e.name; } return t.a + r; }",
        );
        assert_eq!(result.unwrap(), "5TypeError");
    }

    #[test]
    fn reflect_get_passes_receiver_to_proxy_on_prototype_chain() {
        let result = crate::driver::Driver::run_to_string(
            "function main() { const p = new Proxy({}, { get(t, k, r) { return r; } }); const heir = Object.create(p); return [Reflect.get(heir, 'x', Math) === Math, Reflect.get(heir, 'x') === heir].join(); }",
        );
        assert_eq!(result.unwrap(), "true,true");
    }

    #[test]
    fn lone_surrogate_keys_reach_traps_and_key_lists_unchanged() {
        let (result, _) = crate::realm::probe::run(
            "const k = '\\ud83d', seen = []; const p = new Proxy({}, { get(t, key) { seen.push(key === k); }, has(t, key) { seen.push(key === k); return false; } }); p[k]; k in p; seen.push(Object.keys(Object.groupBy([1], () => k))[0] === k, Object.keys(Object.getOwnPropertyDescriptors({ [k]: 1 }))[0] === k); return seen;",
        );
        assert_eq!(result, "true,true,true,true");
    }
}
