//! Private names. Each evaluation of a class makes a key of its own for each private name it
//! declares (`new_name`), so objects of one evaluation are not of another's. The last letter of
//! a key tells what the name is: `f` for a field, `m` a method, `a` an accessor.

use super::native_call::{self, NativeStep};
use super::{BuiltinContext, BuiltinError};
use crate::runtime::heap::property_map::attr;
use crate::runtime::{Heap, JsStr, Value};

pub const PREFIX: &str = "__liora_#";

pub fn is_private_key(key: &str) -> bool {
    key.starts_with(PREFIX)
}

fn fail(ctx: &mut BuiltinContext, message: String) -> BuiltinError {
    BuiltinError::Throw(super::error::type_error(&[Value::String(JsStr::from(message))], ctx.heap))
}

fn text(value: Option<&Value>) -> JsStr {
    match value {
        Some(Value::String(text)) => text.clone(),
        _ => JsStr::from(""),
    }
}

fn shown(key: &str) -> &str {
    crate::frontend::ast::private_source_name(key.split('~').next().unwrap_or(key))
}

/// `(key, kind)`: the key a class evaluation uses for the private name `key` of a field (`f`),
/// method (`m`) or accessor (`a`).
pub fn new_name(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    ctx.heap.private_names += 1;
    let key = format!("{}~{}{}", text(args.first()), ctx.heap.private_names, text(args.get(1)));
    Ok(Value::String(JsStr::from(key)))
}

fn is_object(value: &Value) -> bool {
    !matches!(
        value,
        Value::Undefined | Value::Null | Value::Bool(_) | Value::Int(_) | Value::Number(_) | Value::String(_) | Value::Symbol(_) | Value::BigInt(_)
    )
}

fn present(heap: &Heap, object: &Value, key: &str) -> bool {
    super::object::has_own_property_for_target(Some(object), key, heap)
}

fn accessor(heap: &Heap, object: &Value, key: &str) -> Option<(Value, Value)> {
    let holder = heap.property_holder(object)?;
    heap.js_accessor(holder, key)
}

fn store(heap: &mut Heap, object: &Value, key: &str, value: Value) {
    match object {
        Value::Object(id) => heap.define_own_data(*id, key, value, attr::HIDDEN),
        Value::Array(id) => heap.set_array_prop(*id, key, value),
        Value::Function(index) => heap.set_function_prop(*index, key, value),
        Value::DynamicFunction(index) => heap.set_dynamic_function_prop(*index, key, value),
        other => heap.set_exotic_prop(other, key, value),
    }
}

/// `(object, key)`: whether `object` has the private name.
pub fn has(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let object = args.first().cloned().unwrap_or(Value::Undefined);
    let key = text(args.get(1));
    if !is_object(&object) {
        return Err(fail(ctx, format!("Cannot use 'in' operator to search for '{}' in {}", shown(&key), object)));
    }
    Ok(Value::Bool(present(ctx.heap, &object, &key)))
}

fn need_base(object: &Value, key: &str, doing: [&str; 2], ctx: &mut BuiltinContext) -> Result<(), BuiltinError> {
    match object {
        Value::Undefined | Value::Null => Err(fail(ctx, format!("Cannot {} properties of {object} ({} '{}')", doing[0], doing[1], shown(key)))),
        _ => Ok(()),
    }
}

/// `(object, key)`: the value of the object's private name; throws when it has none.
pub fn get(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let object = args.first().cloned().unwrap_or(Value::Undefined);
    let key = text(args.get(1));
    need_base(&object, &key, ["read", "reading"], ctx)?;
    if !is_object(&object) || !present(ctx.heap, &object, &key) {
        return Err(fail(ctx, format!("Cannot read private member {} from an object whose class did not declare it", shown(&key))));
    }
    if key.ends_with('a') {
        return match accessor(ctx.heap, &object, &key) {
            Some((getter, _)) if !matches!(getter, Value::Undefined) => {
                native_call::run(NativeStep::Call { callee: getter, this_arg: object, args: Vec::new(), then: Box::new(|value, _| NativeStep::Done(value)) }, ctx.heap)
            }
            _ => Err(fail(ctx, format!("'{}' was defined without a getter", shown(&key)))),
        };
    }
    Ok(crate::vm::props::resolve_get_prop(&object, &key, None, ctx.heap))
}

/// `(object, value, key)`: sets the object's private name and gives the value back.
pub fn set(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let object = args.first().cloned().unwrap_or(Value::Undefined);
    let value = args.get(1).cloned().unwrap_or(Value::Undefined);
    let key = text(args.get(2));
    need_base(&object, &key, ["set", "setting"], ctx)?;
    if !is_object(&object) || !present(ctx.heap, &object, &key) {
        return Err(fail(ctx, format!("Cannot write private member {} to an object whose class did not declare it", shown(&key))));
    }
    if key.ends_with('m') {
        return Err(fail(ctx, format!("Private method '{}' is not writable", shown(&key))));
    }
    if key.ends_with('a') {
        return match accessor(ctx.heap, &object, &key) {
            Some((_, setter)) if !matches!(setter, Value::Undefined) => {
                native_call::run(NativeStep::call_with(setter, object, vec![value.clone()], vec![value], |state, _, _| NativeStep::Done(state.into_iter().next().unwrap_or(Value::Undefined))), ctx.heap)
            }
            _ => Err(fail(ctx, format!("'{}' was defined without a setter", shown(&key)))),
        };
    }
    store(ctx.heap, &object, &key, value.clone());
    Ok(value)
}

/// `(object, key, value)`: adds a private field; throws when `object` has the name already.
pub fn add_field(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let object = args.first().cloned().unwrap_or(Value::Undefined);
    let key = text(args.get(1));
    if !is_object(&object) || present(ctx.heap, &object, &key) {
        let message = format!("Cannot initialize {} twice on the same object", shown(&key));
        return Err(fail(ctx, message));
    }
    store(ctx.heap, &object, &key, args.get(2).cloned().unwrap_or(Value::Undefined));
    Ok(Value::Undefined)
}

/// `(object, key, method, getter, setter)`: adds a private method, or an accessor when the
/// method is `undefined`.
pub fn add_method(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let object = args.first().cloned().unwrap_or(Value::Undefined);
    let key = text(args.get(1));
    if !is_object(&object) || present(ctx.heap, &object, &key) {
        let message = format!("Cannot initialize private methods of class twice on the same object ({})", shown(&key));
        return Err(fail(ctx, message));
    }
    let part = |at: usize| args.get(at).cloned().filter(|value| !matches!(value, Value::Undefined));
    if key.ends_with('a') {
        let Some(holder) = ctx.heap.property_holder(&object) else { return Ok(Value::Undefined) };
        let (getter, setter) = (part(3), part(4));
        let getter = getter.or(Some(Value::Undefined));
        let setter = setter.or(Some(Value::Undefined));
        ctx.heap.define_js_accessor(holder, &key, getter, setter);
    } else {
        store(ctx.heap, &object, &key, args.get(2).cloned().unwrap_or(Value::Undefined));
    }
    Ok(Value::Undefined)
}
