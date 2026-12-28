//! Annex B `Object.prototype.__defineGetter__`, `__defineSetter__`, `__lookupGetter__` and `__lookupSetter__`.
use super::native_call::{self, NativeStep};
use super::object::object_descriptors::apply_descriptor;
use super::property_descriptor::Descriptor;
use super::{BuiltinContext, BuiltinError, error, is_callable_value, to_prop_key_with_heap};
use crate::runtime::{Heap, JsStr, Value};

fn nullish_receiver(heap: &mut Heap, name: &str) -> BuiltinError {
    BuiltinError::Throw(error::type_error(&[Value::String(JsStr::from(format!("Object.prototype.{name} called on null or undefined")))], heap))
}

fn holder(value: &Value, heap: &Heap) -> Option<usize> {
    match value {
        Value::Array(_) => heap.setter_holder(value, ""),
        other => heap.property_holder(other),
    }
}

fn lookup(receiver: Value, key: String, getter: bool, heap: &mut Heap) -> Value {
    let mut current = holder(&receiver, heap);
    let mut steps = 0usize;
    while let Some(id) = current {
        if let Some((get, set)) = heap.own_js_accessor(id, &key) {
            return if getter { get } else { set };
        }
        if heap.object_has_own_property(id, &key) {
            return Value::Undefined;
        }
        steps += 1;
        if steps > 100_000 {
            break;
        }
        current = heap.get_proto(id);
    }
    Value::Undefined
}

fn lookup_builtin(args: &[Value], ctx: &mut BuiltinContext, getter: bool) -> Result<Value, BuiltinError> {
    let receiver = args.first().cloned().unwrap_or(Value::Undefined);
    if matches!(receiver, Value::Undefined | Value::Null) {
        return Err(nullish_receiver(ctx.heap, if getter { "__lookupGetter__" } else { "__lookupSetter__" }));
    }
    let key = args.get(1).cloned().unwrap_or(Value::Undefined);
    let step = if native_call::is_object(&key) {
        native_call::to_property_key(key, ctx.heap, Box::new(move |key, heap| NativeStep::Done(lookup(receiver, key, getter, heap))))
    } else {
        let key = to_prop_key_with_heap(&key, ctx.heap);
        NativeStep::Done(lookup(receiver, key, getter, ctx.heap))
    };
    native_call::run(step, ctx.heap)
}

pub fn lookup_getter(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    lookup_builtin(args, ctx, true)
}

pub fn lookup_setter(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    lookup_builtin(args, ctx, false)
}

fn define_builtin(args: &[Value], ctx: &mut BuiltinContext, getter: bool) -> Result<Value, BuiltinError> {
    let name = if getter { "__defineGetter__" } else { "__defineSetter__" };
    let receiver = args.first().cloned().unwrap_or(Value::Undefined);
    if matches!(receiver, Value::Undefined | Value::Null) {
        return Err(nullish_receiver(ctx.heap, name));
    }
    let function = args.get(2).cloned().unwrap_or(Value::Undefined);
    if !is_callable_value(&function, ctx.heap) {
        return Err(BuiltinError::Throw(error::type_error(&[Value::String(JsStr::from(format!("Object.prototype.{name}: expecting function")))], ctx.heap)));
    }
    let key = args.get(1).cloned().unwrap_or(Value::Undefined);
    let define = move |key: String, heap: &mut Heap| {
        let mut desc = Descriptor { enumerable: Some(true), configurable: Some(true), ..Descriptor::default() };
        if getter {
            desc.get = Some(function);
        } else {
            desc.set = Some(function);
        }
        match apply_descriptor(&receiver, &key, desc, heap) {
            Ok(()) => NativeStep::Done(Value::Undefined),
            Err(BuiltinError::Throw(thrown)) => NativeStep::Throw(thrown),
            Err(_) => NativeStep::Done(Value::Undefined),
        }
    };
    let step = if native_call::is_object(&key) {
        native_call::to_property_key(key, ctx.heap, Box::new(move |key, heap| define(key, heap)))
    } else {
        let key = to_prop_key_with_heap(&key, ctx.heap);
        define(key, ctx.heap)
    };
    native_call::run(step, ctx.heap)
}

pub fn define_getter(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    define_builtin(args, ctx, true)
}

pub fn define_setter(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    define_builtin(args, ctx, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::heap::property_map::attr;

    #[test]
    fn lookup_walks_the_prototype_chain() {
        let mut heap = Heap::new();
        let parent = heap.alloc_object();
        heap.define_js_accessor(parent, "p", Some(Value::Int(1)), Some(Value::Undefined));
        let child = heap.alloc_object_with_prototype(Some(parent));
        assert_eq!(lookup(Value::Object(child), "p".into(), true, &mut heap), Value::Int(1));
        heap.define_own_data(child, "p", Value::Int(2), attr::DEFAULT);
        assert_eq!(lookup(Value::Object(child), "p".into(), true, &mut heap), Value::Undefined);
    }
}
