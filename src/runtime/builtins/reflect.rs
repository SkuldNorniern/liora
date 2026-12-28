//! Reflect builtin stubs for test262. apply throws; get/construct implement [[Get]]/[[Construct]].
use crate::runtime::JsStr;

use super::native_call::{self, NativeStep};
use super::{
    BuiltinContext, BuiltinError, error, is_callable_value, to_length, to_prop_key_with_heap,
};
use crate::runtime::{Heap, Value};

fn array_like_to_values(arr: &Value, heap: &crate::runtime::Heap) -> Option<Vec<Value>> {
    let len = match arr {
        Value::Array(id) => heap.array_len(*id),
        Value::Object(id) => {
            let len_val = heap.get_prop(*id, "length");
            to_length(&len_val)
        }
        _ => return None,
    };
    // A script can claim any length.
    if len > 1 << 24 {
        return None;
    }
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let key = i.to_string();
        let val = match arr {
            Value::Array(id) => heap.get_array_prop(*id, &key),
            Value::Object(id) => heap.get_prop(*id, &key),
            _ => Value::Undefined,
        };
        out.push(val);
    }
    Some(out)
}

fn builtin_prop_value(id: u16, key: &str) -> Option<Value> {
    match key {
        "length" => Some(Value::Int(crate::runtime::builtins::length(id))),
        "name" => Some(Value::String(
            JsStr::from(crate::runtime::builtins::name(id).to_string(),
        ))),
        _ => None,
    }
}

fn legacy_regexp_getter_id(key: &str) -> Option<u16> {
    match key {
        "$1" => super::resolve("RegExp", "legacy_get_paren1"),
        "$2" => super::resolve("RegExp", "legacy_get_paren2"),
        "$3" => super::resolve("RegExp", "legacy_get_paren3"),
        "$4" => super::resolve("RegExp", "legacy_get_paren4"),
        "$5" => super::resolve("RegExp", "legacy_get_paren5"),
        "$6" => super::resolve("RegExp", "legacy_get_paren6"),
        "$7" => super::resolve("RegExp", "legacy_get_paren7"),
        "$8" => super::resolve("RegExp", "legacy_get_paren8"),
        "$9" => super::resolve("RegExp", "legacy_get_paren9"),
        "input" | "$_" => super::resolve("RegExp", "legacy_get_input"),
        "lastMatch" | "$&" => super::resolve("RegExp", "legacy_get_last_match"),
        "lastParen" | "$+" => super::resolve("RegExp", "legacy_get_last_paren"),
        "leftContext" | "$`" => super::resolve("RegExp", "legacy_get_left_context"),
        "rightContext" | "$'" => super::resolve("RegExp", "legacy_get_right_context"),
        _ => None,
    }
}

fn legacy_regexp_setter_id(key: &str) -> Option<u16> {
    match key {
        "input" | "$_" => super::resolve("RegExp", "legacy_set_input"),
        _ => None,
    }
}

/// A property key as a trap gets it: a string or a symbol.
fn key_argument(key: Value, heap: &mut Heap) -> Value {
    if matches!(key, Value::String(_)) {
        return key;
    }
    let key = to_prop_key_with_heap(&key, heap);
    heap.property_key_value(&key)
}

/// Throws unless `target` is an object, as every `Reflect` function does.
fn require_object(target: &Value, function: &str, heap: &mut Heap) -> Result<(), BuiltinError> {
    match target {
        Value::Object(_) | Value::Array(_) | Value::Function(_) | Value::DynamicFunction(_) | Value::Builtin(_)
        | Value::BoundFunction(..) | Value::BoundBuiltin(..) | Value::Map(_) | Value::Set(_) | Value::Date(_)
        | Value::Promise(_) | Value::Generator(_) => Ok(()),
        _ => Err(BuiltinError::Throw(error::type_error(
            &[Value::String(JsStr::from(format!("Reflect.{function} called on non-object")))],
            heap,
        ))),
    }
}

/// An object key is converted first, running script, and `function` then runs again with the string key.
fn convert_key(args: &[Value], function: &'static str, heap: &mut Heap) -> Option<Result<Value, BuiltinError>> {
    let key = args.get(1)?;
    if !native_call::needs_to_primitive(key, heap) {
        return None;
    }
    let mut converted = args.to_vec();
    let step = native_call::to_property_key(key.clone(), heap, Box::new(move |text, heap| {
        converted[1] = heap.property_key_value(&text);
        NativeStep::Call {
            callee: Value::Builtin(super::resolve("Reflect", function).unwrap_or_default()),
            this_arg: Value::Undefined,
            args: converted,
            then: Box::new(|answer, _| NativeStep::Done(answer)),
        }
    }));
    Some(native_call::run(step, heap))
}

/// `Reflect.get(target, key, receiver)`: a getter runs with `receiver` as `this`.
pub fn reflect_get(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    require_object(&target, "get", ctx.heap)?;
    let key = args.get(1).cloned().unwrap_or(Value::Undefined);
    let receiver = args.get(2).cloned().unwrap_or_else(|| target.clone());
    if super::generic::is_proxy(&target, ctx.heap) {
        let key = key_argument(key, ctx.heap);
        return super::proxy::trapped_call(&[target, key, receiver], ctx, "get", &reflect_get);
    }
    let step = native_call::to_property_key(
        key,
        ctx.heap,
        Box::new(move |key, heap| {
            if let Value::Object(id) = &target {
                if let Some(getter) = heap.host_getter(*id, &key).or_else(|| heap.js_accessor(*id, &key).map(|(getter, _)| getter)) {
                    if matches!(getter, Value::Undefined) {
                        return NativeStep::Done(Value::Undefined);
                    }
                    return NativeStep::call_held(getter, receiver, Vec::new(), Vec::new(), Box::new(|value, _| NativeStep::Done(value)));
                }
                if let Some(getter_id) = legacy_regexp_getter_id(&key) {
                    let is_regexp_constructor = matches!(heap.intrinsic("RegExp"), Value::Object(regexp_id) if regexp_id == *id);
                    if is_regexp_constructor && heap.object_has_own_property(*id, &key) {
                        let mut ctx = BuiltinContext { heap, program: None };
                        return match super::dispatch(getter_id, &[receiver], &mut ctx) {
                            Ok(value) => NativeStep::Done(value),
                            Err(BuiltinError::Throw(thrown)) => NativeStep::Throw(thrown),
                            Err(_) => NativeStep::Done(Value::Undefined),
                        };
                    }
                }
                return NativeStep::Done(heap.get_prop(*id, &key));
            }
            if let Some(holder) = heap.property_holder(&target)
                && let Some((getter, _)) = heap.js_accessor(holder, &key)
            {
                if matches!(getter, Value::Undefined) {
                    return NativeStep::Done(Value::Undefined);
                }
                return NativeStep::call_held(getter, receiver, Vec::new(), Vec::new(), Box::new(|value, _| NativeStep::Done(value)));
            }
            NativeStep::Done(match &target {
                Value::Array(id) => heap.get_array_prop(*id, &key),
                Value::Builtin(id) => builtin_prop_value(*id, &key).unwrap_or(Value::Undefined),
                other => crate::vm::props::resolve_get_prop(other, &key, None, heap),
            })
        }),
    );
    native_call::run(step, ctx.heap)
}

pub fn reflect_apply(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let a = args;
    if a.len() < 3 {
        return Err(BuiltinError::Throw(error::type_error(
            &[Value::String(
                JsStr::from("Reflect.apply requires 3 arguments (target, thisArgument, argumentsList)"
                    .to_string(),
            ))],
            ctx.heap,
        )));
    }
    // Built-in constructors are objects whose `__call__` is the function.
    let target = match &a[0] {
        Value::Object(id) if !ctx.heap.is_proxy_object(*id) && ctx.heap.host_function_binding(*id).is_none() => match ctx.heap.get_prop(*id, "__call__") {
            Value::Builtin(builtin_id) => Value::Builtin(builtin_id),
            _ => a[0].clone(),
        },
        other => other.clone(),
    };
    let this_arg = a[1].clone();
    let args_array = a[2].clone();
    let is_callable = is_callable_value(&target, ctx.heap);
    if !is_callable {
        return Err(BuiltinError::Throw(error::type_error(
            &[Value::String(
                JsStr::from("Reflect.apply: target is not callable".to_string(),
            ))],
            ctx.heap,
        )));
    }
    if let Value::Object(list_id) = args_array {
        let (callee, this_value) = (target.clone(), this_arg.clone());
        let step = super::array_generic::read_array_like(
            list_id,
            ctx.heap,
            Box::new(move |values, heap| {
                let list = match values {
                    Value::Array(id) => heap.array_elements(id).map(<[Value]>::to_vec).unwrap_or_default(),
                    _ => Vec::new(),
                };
                super::native_call::NativeStep::call_held(callee, this_value, list, Vec::new(), Box::new(|result, _| super::native_call::NativeStep::Done(result)))
            }),
        );
        return super::native_call::run(step, ctx.heap);
    }
    let apply_args = array_like_to_values(&args_array, ctx.heap).ok_or_else(|| {
        BuiltinError::Throw(error::type_error(
            &[Value::String(
                JsStr::from("Reflect.apply: argumentsList must be an object".to_string(),
            ))],
            ctx.heap,
        ))
    })?;
    Err(BuiltinError::Invoke {
        callee: target,
        this_arg,
        args: apply_args,
        new_object: None,
    })
}

/// A constructor's result replaces the new object only when it is an object (functions included).
fn is_object_result(value: &Value) -> bool {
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
            | Value::BoundBuiltin(..)
            | Value::BoundFunction(..)
            | Value::Generator(_)
            | Value::Promise(_)
    )
}

/// The getter behind `newTarget.prototype`, when it is an accessor.
fn prototype_getter(new_target: &Value, heap: &crate::runtime::Heap) -> Option<Value> {
    let holder = heap.property_holder(new_target)?;
    let (getter, _) = heap.js_accessor(holder, "prototype")?;
    (!matches!(getter, Value::Undefined)).then_some(getter)
}

pub fn reflect_construct(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let a = args;
    let first = a.first().ok_or_else(|| {
        BuiltinError::Throw(error::type_error(
            &[Value::String(
                JsStr::from("Reflect.construct requires at least 2 arguments".to_string(),
            ))],
            ctx.heap,
        ))
    })?;
    let args_array = a.get(1).cloned().unwrap_or(Value::Undefined);
    let mut construct_args = array_like_to_values(&args_array, ctx.heap).ok_or_else(|| {
        BuiltinError::Throw(error::type_error(
            &[Value::String(
                JsStr::from("Reflect.construct: argumentsList must be an object".to_string(),
            ))],
            ctx.heap,
        ))
    })?;
    // The new object inherits from `newTarget.prototype` (default: target).
    let mut target = first.clone();
    let mut new_target = a.get(2).cloned().unwrap_or_else(|| first.clone());
    // A bound function constructs as its target, with its bound arguments
    // first; as `new.target` it stands for that target.
    while let Value::BoundFunction(bound) = target.clone() {
        construct_args.splice(0..0, bound.args.iter().cloned());
        if let (Value::BoundFunction(nt), Value::BoundFunction(t)) = (&new_target, &target)
            && std::rc::Rc::ptr_eq(nt, t)
        {
            new_target = bound.target.clone();
        }
        target = bound.target.clone();
    }
    if !super::is_constructor(&target, ctx.program, ctx.heap) {
        return Err(BuiltinError::Throw(error::type_error(
            &[Value::String(JsStr::from("Reflect.construct: target is not a constructor"))],
            ctx.heap,
        )));
    }
    if !super::is_constructor(&new_target, ctx.program, ctx.heap) {
        return Err(BuiltinError::Throw(error::type_error(
            &[Value::String(JsStr::from("Reflect.construct: newTarget is not a constructor".to_string()))],
            ctx.heap,
        )));
    }
    if let Value::Object(proxy_id) = &target
        && ctx.heap.is_proxy_object(*proxy_id)
    {
        return super::proxy::construct(*proxy_id, construct_args, new_target, ctx);
    }
    match &new_target {
        Value::Function(index) => {
            ctx.heap.ensure_function_prototype(*index);
        }
        Value::DynamicFunction(index) => {
            ctx.heap.ensure_dynamic_function_prototype(*index);
        }
        _ => {}
    }
    let new_target_proto = match crate::vm::props::resolve_get_prop(&super::proxy::behind_plain_proxies(&new_target, ctx.heap), "prototype", None, ctx.heap) {
        Value::Object(id) => Some(id),
        _ => None,
    };
    let new_object = ctx.heap.alloc_object();
    if let Some(proto) = new_target_proto {
        ctx.heap.set_prototype(new_object, Some(proto));
    }
    let explicit_target = a.len() > 2;
    let new_obj_value = Value::Object(new_object);
    let adopt = move |result: Value, heap: &mut crate::runtime::Heap| {
        if explicit_target {
            heap.bind_super_result(&Value::Object(new_object), result)
        } else {
            result
        }
    };
    match &target {
        Value::Object(obj_id) => {
            let ctor = ctx.heap.get_prop(*obj_id, "__call__");
            match ctor {
                Value::Builtin(builtin_id) => {
                    let mut call_args = construct_args;
                    if ctx.heap.builtin_takes_receiver(builtin_id) {
                        call_args.insert(0, new_obj_value.clone());
                    }
                    ctx.heap.constructing_builtin = true;
                    if super::collections::constructs(builtin_id) {
                        ctx.heap.collection_target = Some(new_target.clone());
                    }
                    let outcome = super::dispatch(builtin_id, &call_args, ctx);
                    ctx.heap.constructing_builtin = false;
                    match outcome {
                        Ok(result) => {
                            let use_result = is_object_result(&result);
                            let made = if use_result { adopt(result, ctx.heap) } else { new_obj_value };
                            match prototype_getter(&new_target, ctx.heap) {
                                Some(getter) if super::temporal::owns(builtin_id) => {
                                    let step = NativeStep::call_held(
                                        getter,
                                        new_target.clone(),
                                        Vec::new(),
                                        vec![made.clone()],
                                        Box::new(move |read, heap| {
                                            if let (Value::Object(prototype), Value::Object(id)) = (&read, &made) {
                                                heap.set_prototype(*id, Some(*prototype));
                                            }
                                            NativeStep::Done(made)
                                        }),
                                    );
                                    native_call::run(step, ctx.heap)
                                }
                                _ => Ok(made),
                            }
                        }
                        Err(BuiltinError::Throw(v)) => Err(BuiltinError::Throw(v)),
                        Err(invoke @ BuiltinError::Invoke { .. }) => Err(invoke),
                        Err(BuiltinError::Invoke { .. }) => {
                            Err(BuiltinError::Throw(Value::String(
                                JsStr::from("Reflect.construct: constructor returned Invoke".to_string(),
                            ))))
                        }
                        Err(BuiltinError::ResumeGenerator { .. }) => {
                            Err(BuiltinError::Throw(Value::String(
                                JsStr::from("Reflect.construct: cannot construct generator".to_string(),
                            ))))
                        }
                    }
                }
                Value::Function(_) | Value::DynamicFunction(_) if !matches!(new_target, Value::Undefined) => {
                    ctx.heap.pending_construct_target = Some(new_target.clone());
                    Err(BuiltinError::Invoke {
                        callee: target.clone(),
                        this_arg: new_obj_value,
                        args: construct_args,
                        new_object: Some(new_object),
                    })
                }
                Value::Function(_) | Value::DynamicFunction(_) => Err(BuiltinError::Invoke {
                    callee: target.clone(),
                    this_arg: new_obj_value,
                    args: construct_args,
                    new_object: Some(new_object),
                }),
                _ => Err(BuiltinError::Throw(error::type_error(
                    &[Value::String(
                        JsStr::from("Reflect.construct: target is not a constructor".to_string(),
                    ))],
                    ctx.heap,
                ))),
            }
        }
        Value::Function(_) | Value::DynamicFunction(_) => {
            ctx.heap.pending_construct_target = Some(new_target.clone());
            Err(BuiltinError::Invoke {
                callee: target.clone(),
                this_arg: new_obj_value,
                args: construct_args,
                new_object: Some(new_object),
            })
        }
        Value::Builtin(builtin_id) => match super::dispatch(*builtin_id, &construct_args, ctx) {
            Ok(result) => {
                let use_result = is_object_result(&result);
                Ok(if use_result { adopt(result, ctx.heap) } else { new_obj_value })
            }
            Err(BuiltinError::Throw(v)) => Err(BuiltinError::Throw(v)),
            Err(BuiltinError::Invoke { .. }) => Err(BuiltinError::Throw(Value::String(
                JsStr::from("Reflect.construct: nested construct".to_string(),
            )))),
            Err(BuiltinError::ResumeGenerator { .. }) => Err(BuiltinError::Throw(Value::String(
                JsStr::from("Reflect.construct: cannot construct generator".to_string(),
            )))),
        },
        _ => Err(BuiltinError::Throw(error::type_error(
            &[Value::String(
                JsStr::from("Reflect.construct: target is not a constructor".to_string(),
            ))],
            ctx.heap,
        ))),
    }
}

/// `Reflect.set(target, key, value, receiver)`: a setter runs with
/// `receiver` as `this`; otherwise the value lands on the receiver.
pub fn reflect_set(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    require_object(&target, "set", ctx.heap)?;
    let key = args.get(1).cloned().unwrap_or(Value::Undefined);
    let value = args.get(2).cloned().unwrap_or(Value::Undefined);
    let receiver = args.get(3).cloned().unwrap_or_else(|| target.clone());
    if super::generic::is_proxy(&target, ctx.heap) {
        let key = key_argument(key, ctx.heap);
        return super::proxy::trapped_call(&[target, key, value, receiver], ctx, "set", &reflect_set);
    }
    let step = native_call::to_property_key(
        key,
        ctx.heap,
        Box::new(move |key, heap| {
            if let Value::Object(id) = &target {
                if let Some(setter) = heap.host_setter(*id, &key).or_else(|| heap.js_accessor(*id, &key).map(|(_, setter)| setter)) {
                    if matches!(setter, Value::Undefined) {
                        return NativeStep::Done(Value::Bool(false));
                    }
                    return NativeStep::call_held(setter, receiver, vec![value], Vec::new(), Box::new(|_, _| NativeStep::Done(Value::Bool(true))));
                }
                if let Some(setter_id) = legacy_regexp_setter_id(&key) {
                    let is_regexp_constructor = matches!(heap.intrinsic("RegExp"), Value::Object(regexp_id) if regexp_id == *id);
                    if is_regexp_constructor && heap.object_has_own_property(*id, &key) {
                        let mut ctx = BuiltinContext { heap, program: None };
                        return match super::dispatch(setter_id, &[receiver, value], &mut ctx) {
                            Err(BuiltinError::Throw(thrown)) => NativeStep::Throw(thrown),
                            _ => NativeStep::Done(Value::Bool(true)),
                        };
                    }
                }
            }
            if let Value::Object(id) = &target {
                let mut holder = Some(*id);
                while let Some(current) = holder {
                    if let Some(attrs) = heap.own_property_attrs(current, &key) {
                        if attrs & crate::runtime::heap::property_map::attr::WRITABLE == 0 {
                            return NativeStep::Done(Value::Bool(false));
                        }
                        break;
                    }
                    holder = heap.get_proto(current);
                }
            }
            match &receiver {
                Value::Object(id) if !heap.is_proxy_object(*id) => {
                    match heap.own_property_attrs(*id, &key) {
                        Some(attrs) if attrs & crate::runtime::heap::property_map::attr::WRITABLE == 0 => return NativeStep::Done(Value::Bool(false)),
                        Some(_) if heap.js_accessor(*id, &key).is_some() => return NativeStep::Done(Value::Bool(false)),
                        None if !heap.is_extensible(*id) => return NativeStep::Done(Value::Bool(false)),
                        _ => {}
                    }
                }
                Value::Undefined | Value::Null | Value::Bool(_) | Value::Int(_) | Value::Number(_) | Value::String(_) | Value::Symbol(_) | Value::BigInt(_) => {
                    return NativeStep::Done(Value::Bool(false));
                }
                _ => {}
            }
            // A proxy as the receiver has the property defined on it, or on what it stands for.
            let mut receiver = receiver;
            while let Value::Object(id) = receiver
                && let Some(behind) = heap.proxy_target_value(id)
            {
                if let Some(handler @ Value::Object(handler_id)) = heap.proxy_handler_value(id) {
                    let trap = heap.get_prop(handler_id, "defineProperty");
                    if is_callable_value(&trap, heap) {
                        let descriptor = heap.alloc_object();
                        heap.set_prop(descriptor, "value", value);
                        if !super::proxy::ordinary_has(&behind, &key, heap) {
                            for name in ["writable", "enumerable", "configurable"] {
                                heap.set_prop(descriptor, name, Value::Bool(true));
                            }
                        }
                        let key = heap.property_key_value(&key);
                        return NativeStep::Call {
                            callee: trap,
                            this_arg: handler,
                            args: vec![behind, key, Value::Object(descriptor)],
                            then: Box::new(|defined, _| NativeStep::Done(Value::Bool(super::is_truthy(&defined)))),
                        };
                    }
                }
                receiver = behind;
            }
            let stored = match &receiver {
                Value::Object(id) => {
                    heap.set_prop(*id, &key, value);
                    true
                }
                Value::Array(id) => {
                    heap.set_array_prop(*id, &key, value);
                    true
                }
                Value::Function(index) => {
                    heap.set_function_prop(*index, &key, value);
                    true
                }
                Value::DynamicFunction(index) => {
                    heap.set_dynamic_function_prop(*index, &key, value);
                    true
                }
                other => match heap.exotic_object_mut(other) {
                    Some(id) => {
                        heap.set_prop(id, &key, value);
                        true
                    }
                    None => false,
                },
            };
            NativeStep::Done(Value::Bool(stored))
        }),
    );
    native_call::run(step, ctx.heap)
}

/// `Reflect.defineProperty(target, key, descriptor)`.
pub fn reflect_define_property(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    require_object(&target, "defineProperty", ctx.heap)?;
    if let Some(result) = convert_key(args, "defineProperty", ctx.heap) {
        return result;
    }
    let key = args.get(1).cloned().unwrap_or(Value::Undefined);
    let descriptor = args.get(2).cloned().unwrap_or(Value::Undefined);
    if !native_call::is_object(&descriptor) {
        return Err(BuiltinError::Throw(error::type_error(
            &[Value::String(JsStr::from("Property description must be an object".to_string()))],
            ctx.heap,
        )));
    }
    if super::generic::is_proxy(&target, ctx.heap) {
        return super::proxy::trapped_call(args, ctx, "defineProperty", &|a, c| reflect_define_property(a, c));
    }
    let step = native_call::to_property_key(
        key,
        ctx.heap,
        Box::new(move |key, heap| {
            super::object::object_descriptors::define_property_step(target, key, descriptor, true, heap)
        }),
    );
    native_call::run(step, ctx.heap)
}

pub fn reflect_get_own_property_descriptor(
    args: &[Value],
    ctx: &mut BuiltinContext,
) -> Result<Value, BuiltinError> {
    let a = args;
    if a.len() < 2 {
        return Err(BuiltinError::Throw(error::type_error(
            &[Value::String(
                JsStr::from("Reflect.getOwnPropertyDescriptor requires 2 arguments".to_string(),
            ))],
            ctx.heap,
        )));
    }
    require_object(&a[0], "getOwnPropertyDescriptor", ctx.heap)?;
    if let Some(result) = convert_key(a, "getOwnPropertyDescriptor", ctx.heap) {
        return result;
    }
    super::proxy::own_descriptor(a, ctx)
}

pub fn reflect_has(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let a = args;
    if a.len() < 2 {
        return Err(BuiltinError::Throw(error::type_error(
            &[Value::String(
                JsStr::from("Reflect.has requires 2 arguments".to_string(),
            ))],
            ctx.heap,
        )));
    }
    let target = a[0].clone();
    require_object(&target, "has", ctx.heap)?;
    if let Some(result) = convert_key(a, "has", ctx.heap) {
        return result;
    }
    if super::generic::is_proxy(&target, ctx.heap) {
        let key = key_argument(a[1].clone(), ctx.heap);
        return super::proxy::trapped_call(&[target, key], ctx, "has", &reflect_has);
    }
    let key = to_prop_key_with_heap(&a[1], ctx.heap);
    match &target {
        Value::Object(id) => Ok(Value::Bool(ctx.heap.object_has_property(*id, &key))),
        Value::Array(id) => Ok(Value::Bool(ctx.heap.array_has_property(*id, &key))),
        Value::Function(_) | Value::DynamicFunction(_) | Value::Builtin(_) | Value::BoundBuiltin(_, _, _) | Value::BoundFunction(_)
        | Value::Map(_) | Value::Set(_) | Value::Date(_) | Value::Promise(_) | Value::Generator(_) => {
            crate::vm::ops::in_check(&a[1], &target, ctx.heap).map(Value::Bool).map_err(|message| BuiltinError::Throw(Value::String(JsStr::from(message))))
        }
        _ => Err(BuiltinError::Throw(error::type_error(
            &[Value::String(JsStr::from("Reflect.has called on non-object".to_string()))],
            ctx.heap,
        ))),
    }
}

/// `Reflect.ownKeys(target)`: the own string keys, as an array.
pub fn reflect_own_keys(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    require_object(&target, "ownKeys", ctx.heap)?;
    let names = super::object::object_descriptors::get_own_property_names(&[target.clone()], ctx.heap);
    let symbols = super::object::object_descriptors::get_own_property_symbols(&[target], ctx.heap);
    if let (Value::Array(names), Value::Array(symbols)) = (&names, &symbols) {
        for index in 0..ctx.heap.array_len(*symbols) {
            let symbol = ctx.heap.get_array_prop(*symbols, &index.to_string());
            ctx.heap.array_push(*names, symbol);
        }
    }
    Ok(names)
}

pub fn reflect_get_prototype_of(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    require_object(args.first().unwrap_or(&Value::Undefined), "getPrototypeOf", ctx.heap)?;
    super::proxy::object_get_prototype_of(args, ctx)
}

pub fn reflect_is_extensible(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    require_object(args.first().unwrap_or(&Value::Undefined), "isExtensible", ctx.heap)?;
    super::proxy::object_is_extensible(args, ctx)
}

/// `Reflect.preventExtensions(target)`: whether the target accepts no more properties.
pub fn reflect_prevent_extensions(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    require_object(args.first().unwrap_or(&Value::Undefined), "preventExtensions", ctx.heap)?;
    super::proxy::reflect_prevent_extensions_trapped(args, ctx, &|a, c| {
        super::object::prevent_extensions(a, c.heap);
        Ok(Value::Bool(true))
    })
}

/// `Reflect.setPrototypeOf(target, proto)`: true when the prototype is set.
pub fn reflect_set_prototype_of(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    require_object(&target, "setPrototypeOf", ctx.heap)?;
    let proto = match args.get(1) {
        Some(Value::Object(id)) => Some(*id),
        Some(Value::Null) => None,
        _ => {
            return Err(BuiltinError::Throw(error::type_error(
                &[Value::String(JsStr::from("Reflect.setPrototypeOf: prototype must be an object or null".to_string()))],
                ctx.heap,
            )));
        }
    };
    let Value::Object(id) = target else {
        return Ok(Value::Bool(false));
    };
    if !ctx.heap.is_extensible(id) && ctx.heap.get_proto(id) != proto {
        return Ok(Value::Bool(false));
    }
    let mut ancestor = proto;
    while let Some(next) = ancestor {
        if next == id {
            return Ok(Value::Bool(false));
        }
        if ctx.heap.is_proxy_object(next) {
            break;
        }
        ancestor = ctx.heap.get_proto(next);
    }
    ctx.heap.set_prototype(id, proto);
    Ok(Value::Bool(true))
}

pub fn reflect_delete_property(
    args: &[Value],
    ctx: &mut BuiltinContext,
) -> Result<Value, BuiltinError> {
    let a = args;
    if a.len() < 2 {
        return Err(BuiltinError::Throw(error::type_error(
            &[Value::String(
                JsStr::from("Reflect.deleteProperty requires 2 arguments".to_string(),
            ))],
            ctx.heap,
        )));
    }
    let target = a.first().ok_or_else(|| {
        BuiltinError::Throw(error::type_error(
            &[Value::String(
                JsStr::from("Reflect.deleteProperty: target required".to_string(),
            ))],
            ctx.heap,
        ))
    })?;
    require_object(target, "deleteProperty", ctx.heap)?;
    if let Some(result) = convert_key(a, "deleteProperty", ctx.heap) {
        return result;
    }
    if super::generic::is_proxy(target, ctx.heap) {
        let key = key_argument(a[1].clone(), ctx.heap);
        return super::proxy::trapped_call(&[target.clone(), key], ctx, "deleteProperty", &reflect_delete_property);
    }
    let key = to_prop_key_with_heap(a.get(1).unwrap_or(&Value::Undefined), ctx.heap);
    let deleted = super::proxy::ordinary_delete(target, &key, ctx.heap);
    Ok(Value::Bool(deleted))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Heap;

    #[test]
    fn reflect_apply_requires_three_args() {
        let mut heap = Heap::new();
        let mut ctx = BuiltinContext { heap: &mut heap, program: None };
        let r = reflect_apply(&[], &mut ctx);
        assert!(r.is_err());
        assert!(matches!(r, Err(BuiltinError::Throw(_))));
    }

    #[test]
    fn reflect_apply_returns_invoke() {
        let mut heap = Heap::new();
        let builtin_id =
            crate::runtime::builtins::resolve("Array", "isArray").expect("isArray builtin");
        let target = Value::Builtin(builtin_id);
        let this_arg = Value::Undefined;
        let args_array = heap.alloc_array();
        heap.array_push(args_array, Value::Int(1));
        heap.array_push(args_array, Value::Int(2));
        let args = [target, this_arg, Value::Array(args_array)];
        let mut ctx = BuiltinContext { heap: &mut heap, program: None };
        let r = reflect_apply(&args, &mut ctx);
        assert!(
            r.is_err(),
            "Reflect.apply returns Err(Invoke) to trigger VM dispatch"
        );
        if let Err(BuiltinError::Invoke {
            callee,
            this_arg,
            args: invoke_args,
            new_object,
        }) = r
        {
            assert!(matches!(callee, Value::Builtin(_)));
            assert!(matches!(this_arg, Value::Undefined));
            assert_eq!(invoke_args.len(), 2);
            assert_eq!(new_object, None);
        } else {
            panic!("expected Invoke");
        }
    }

    #[test]
    fn reflect_apply_rejects_non_callable_object_target() {
        let mut heap = Heap::new();
        let target = Value::Object(heap.alloc_object());
        let args_array = heap.alloc_array();
        let mut ctx = BuiltinContext { heap: &mut heap, program: None };
        let args = [target, Value::Undefined, Value::Array(args_array)];
        let result = reflect_apply(&args, &mut ctx);
        assert!(matches!(result, Err(BuiltinError::Throw(_))));
    }

    #[test]
    fn reflect_apply_rejects_non_object_arguments_list() {
        let mut heap = Heap::new();
        let builtin_id =
            crate::runtime::builtins::resolve("Array", "isArray").expect("isArray builtin");
        let mut ctx = BuiltinContext { heap: &mut heap, program: None };
        let args = [Value::Builtin(builtin_id), Value::Undefined, Value::Int(1)];
        let result = reflect_apply(&args, &mut ctx);
        assert!(matches!(result, Err(BuiltinError::Throw(_))));
    }

    #[test]
    fn reflect_get_returns_property() {
        let mut heap = Heap::new();
        let obj_id = heap.alloc_object();
        heap.set_prop(obj_id, "x", Value::Int(42));
        let mut ctx = BuiltinContext { heap: &mut heap, program: None };
        let args = [Value::Object(obj_id), Value::String(JsStr::from("x".to_string()))];
        let r = reflect_get(&args, &mut ctx);
        assert!(r.is_ok(), "reflect_get failed: {:?}", r);
        let v = r.unwrap();
        assert_eq!(v, Value::Int(42));
    }

    #[test]
    fn reflect_construct_requires_two_args() {
        let mut heap = Heap::new();
        let mut ctx = BuiltinContext { heap: &mut heap, program: None };
        let r = reflect_construct(&[], &mut ctx);
        assert!(r.is_err());
        assert!(matches!(r, Err(BuiltinError::Throw(_))));
    }

    #[test]
    fn reflect_construct_error() {
        let mut heap = Heap::new();
        let error_ctor = heap.intrinsic("Error");
        let args_array = heap.alloc_array();
        heap.array_push(args_array, Value::String(JsStr::from("test message".to_string())));
        let mut ctx = BuiltinContext { heap: &mut heap, program: None };
        let args = [error_ctor, Value::Array(args_array)];
        let r = reflect_construct(&args, &mut ctx);
        assert!(r.is_ok(), "reflect_construct failed: {:?}", r);
        let v = r.unwrap();
        assert!(matches!(v, Value::Object(_)));
        if let Value::Object(id) = v {
            let msg = heap.get_prop(id, "message");
            assert!(matches!(msg, Value::String(s) if s == "test message"));
        }
    }

    #[test]
    fn reflect_construct_rejects_non_object_arguments_list() {
        let mut heap = Heap::new();
        let error_ctor = heap.intrinsic("Error");
        let mut ctx = BuiltinContext { heap: &mut heap, program: None };
        let args = [error_ctor, Value::Undefined];
        let result = reflect_construct(&args, &mut ctx);
        assert!(matches!(result, Err(BuiltinError::Throw(_))));
    }
}
