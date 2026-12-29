//! `Iterator.from` and `%WrapForValidIteratorPrototype%`.
use crate::runtime::{Heap, JsStr, Value};

use super::native_call::{self, NativeStep, is_object};
use super::{BuiltinContext, BuiltinError, error, is_callable_value};

fn type_error(heap: &mut Heap, text: &str) -> Value {
    error::type_error(&[Value::String(JsStr::from(text.to_string()))], heap)
}

fn iterator_prototype(heap: &Heap) -> Option<usize> {
    let Value::Object(constructor) = heap.intrinsic("Iterator") else { return None };
    heap.get_prop(constructor, "prototype").as_object_id()
}

/// `%WrapForValidIteratorPrototype%`, made on first use and kept on the `Iterator` constructor.
fn wrapper_prototype(heap: &mut Heap) -> Option<usize> {
    let Value::Object(constructor) = heap.intrinsic("Iterator") else { return None };
    if let Value::Object(existing) = heap.get_prop(constructor, "__wrap_for_valid_iterator_prototype") {
        return Some(existing);
    }
    let prototype = heap.alloc_object_with_prototype(iterator_prototype(heap));
    let next = super::resolve("Iterator", "wrapNext")?;
    let ret = super::resolve("Iterator", "wrapReturn")?;
    let attrs = crate::runtime::heap::property_map::attr::WRITABLE | crate::runtime::heap::property_map::attr::CONFIGURABLE;
    heap.define_own_data(prototype, "next", Value::Builtin(next), attrs);
    heap.define_own_data(prototype, "return", Value::Builtin(ret), attrs);
    heap.set_prop(constructor, "__wrap_for_valid_iterator_prototype", Value::Object(prototype));
    Some(prototype)
}

pub fn from(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    if !is_object(&value) && !matches!(value, Value::String(_)) {
        return Err(BuiltinError::Throw(type_error(ctx.heap, "Iterator.from requires an object or a string")));
    }
    let step = native_call::get_with(value.clone(), "Symbol.iterator", ctx.heap, vec![value], method_read, thrown);
    native_call::run(step, ctx.heap)
}

fn thrown(_: Vec<Value>, thrown: Value, _: &mut Heap) -> NativeStep {
    NativeStep::Throw(thrown)
}

fn method_read(state: Vec<Value>, method: Value, heap: &mut Heap) -> NativeStep {
    let value = state.into_iter().next().unwrap_or(Value::Undefined);
    if matches!(method, Value::Undefined | Value::Null) {
        return direct(value, heap);
    }
    NativeStep::call_with(method, value, Vec::new(), Vec::new(), |_, iterator, heap| direct(iterator, heap))
}

fn direct(iterator: Value, heap: &mut Heap) -> NativeStep {
    if !is_object(&iterator) {
        return NativeStep::Throw(type_error(heap, "Iterator.from: iterator is not an object"));
    }
    native_call::get_with(iterator.clone(), "next", heap, vec![iterator], |state, next, heap| {
        let iterator = state.into_iter().next().unwrap_or(Value::Undefined);
        if let Some(prototype) = iterator_prototype(heap)
            && super::object::is_prototype_of(&[Value::Object(prototype), iterator.clone()], heap) == Value::Bool(true)
        {
            return NativeStep::Done(iterator);
        }
        let Some(prototype) = wrapper_prototype(heap) else { return NativeStep::Done(iterator) };
        let wrapper = heap.alloc_object_with_prototype(Some(prototype));
        heap.set_prop(wrapper, "__iter_wrapped_target", iterator);
        heap.set_prop(wrapper, "__iter_wrapped_next", next);
        NativeStep::Done(Value::Object(wrapper))
    }, thrown)
}

fn wrapped(args: &[Value], heap: &mut Heap) -> Result<(Value, Value), BuiltinError> {
    match args.first() {
        Some(Value::Object(id)) if is_object(&heap.get_prop(*id, "__iter_wrapped_target")) => Ok((heap.get_prop(*id, "__iter_wrapped_target"), heap.get_prop(*id, "__iter_wrapped_next"))),
        _ => Err(BuiltinError::Throw(type_error(heap, "%WrapForValidIteratorPrototype% method called on incompatible receiver"))),
    }
}

pub fn wrap_next(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (iterator, next) = wrapped(args, ctx.heap)?;
    Err(BuiltinError::Invoke { callee: next, this_arg: iterator, args: Vec::new(), new_object: None })
}

pub fn wrap_return(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (iterator, _) = wrapped(args, ctx.heap)?;
    let step = native_call::get_with(iterator.clone(), "return", ctx.heap, vec![iterator], |state, method, heap| {
        let iterator = state.into_iter().next().unwrap_or(Value::Undefined);
        if matches!(method, Value::Undefined | Value::Null) {
            let result = heap.alloc_object();
            heap.set_prop(result, "value", Value::Undefined);
            heap.set_prop(result, "done", Value::Bool(true));
            return NativeStep::Done(Value::Object(result));
        }
        if !is_callable_value(&method, heap) {
            return NativeStep::Throw(type_error(heap, "iterator.return is not callable"));
        }
        NativeStep::Call { callee: method, this_arg: iterator, args: Vec::new(), then: Box::new(|result, _| NativeStep::Done(result)) }
    }, thrown);
    native_call::run(step, ctx.heap)
}
