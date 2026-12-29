use crate::runtime::JsStr;
use crate::runtime::{Heap, Value};
use super::{BuiltinContext, BuiltinError};

fn make_error(heap: &mut Heap, message: Option<String>, constructor_name: &str) -> Value {
    let prototype = match heap.intrinsic(constructor_name) {
        Value::Object(ctor) => match heap.get_prop(ctor, "prototype") {
            Value::Object(proto) => Some(proto),
            _ => None,
        },
        _ => None,
    };
    let obj_id = heap.alloc_object_with_prototype(prototype);
    heap.record_error_object(obj_id);
    let hidden = crate::runtime::heap::property_map::attr::HIDDEN;
    if let Some(text) = &message {
        heap.define_own_data(obj_id, "message", Value::String(JsStr::from(text.clone())), hidden);
    }
    let msg = message.unwrap_or_default();
    let frames = heap.pending_error_frames.take().unwrap_or_default();
    let stack = stack_text(&error_header(constructor_name, &msg), &frames);
    heap.define_own_data(obj_id, "stack", Value::String(JsStr::from(stack)), hidden);
    Value::Object(obj_id)
}

/// `Name: message` as a stack's first line (just the name when there is no message).
fn error_header(name: &str, message: &str) -> String {
    if message.is_empty() { name.to_string() } else { format!("{name}: {message}") }
}

fn stack_text(header: &str, frames: &[String]) -> String {
    if frames.is_empty() { header.to_string() } else { format!("{header}\n{}", frames.join("\n")) }
}

/// `Error.captureStackTrace(target)`: gives `target` a `stack` naming the call site.
pub fn capture_stack_trace(args: &[Value], heap: &mut Heap) -> Value {
    let frames = heap.pending_error_frames.take().unwrap_or_default();
    if let Some(Value::Object(id)) = args.first() {
        let id = *id;
        let name = match heap.get_prop(id, "name") {
            Value::String(name) => name,
            _ => "Error".to_string().into(),
        };
        let message = match heap.get_prop(id, "message") {
            Value::String(message) => message,
            _ => String::new().into(),
        };
        let stack = stack_text(&error_header(&name, &message), &frames);
        heap.set_prop(id, "stack", Value::String(JsStr::from(stack)));
    }
    Value::Undefined
}

fn is_likely_this_arg(v: &Value) -> bool {
    matches!(
        v,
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

/// The `(message, options)` of an error constructor's arguments, which may follow a receiver.
fn constructor_args(args: &[Value]) -> (Option<&Value>, Option<&Value>) {
    match args {
        [first, message, rest @ ..] if is_likely_this_arg(first) => (Some(message), rest.first()),
        [first] if is_likely_this_arg(first) => (None, None),
        _ => (args.first(), args.get(1)),
    }
}

/// An error made by its constructor: the message as text, and `cause` when the options have one.
fn construct(args: &[Value], constructor_name: &str, heap: &mut Heap) -> Value {
    let (message, options) = constructor_args(args);
    let message = message.filter(|v| !matches!(v, Value::Undefined)).map(|v| v.to_string());
    let error = make_error(heap, message, constructor_name);
    if let (Value::Object(id), Some(Value::Object(options))) = (&error, options)
        && heap.object_has_property(*options, "cause")
    {
        let cause = heap.get_prop(*options, "cause");
        heap.define_own_data(*id, "cause", cause, super::super::heap::property_map::attr::WRITABLE | super::super::heap::property_map::attr::CONFIGURABLE);
    }
    error
}

/// `AggregateError(errors, message, options)`: the message is converted first, then `cause` is
/// read, then the iterable is walked into the own `errors` array.
pub fn aggregate_error(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    super::native_call::with_primitive_at(args, 1, super::native_call::Hint::String, aggregate_converted, ctx)
}

fn aggregate_converted(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let message = args.get(1).filter(|value| !matches!(value, Value::Undefined)).map(|value| value.to_string());
    let error = make_error(ctx.heap, message, "AggregateError");
    if let (Value::Object(id), Some(Value::Object(options))) = (&error, args.get(2))
        && ctx.heap.object_has_property(*options, "cause")
    {
        let cause = ctx.heap.get_prop(*options, "cause");
        ctx.heap.define_own_data(*id, "cause", cause, super::super::heap::property_map::attr::WRITABLE | super::super::heap::property_map::attr::CONFIGURABLE);
    }
    let list = ctx.heap.alloc_array();
    let items = super::native_call::Items::new(
        vec![error, Value::Array(list)],
        |heap, state, value| {
            if let Some(Value::Array(list)) = state.get(1) {
                heap.array_push(*list, value);
            }
            Ok(())
        },
        |heap, state| {
            if let (Some(Value::Object(id)), Some(list)) = (state.first(), state.get(1)) {
                heap.define_own_data(*id, "errors", list.clone(), crate::runtime::heap::property_map::attr::HIDDEN);
            }
            state.into_iter().next().unwrap_or(Value::Undefined)
        },
    );
    let step = super::native_call::for_each_value(args.first().cloned().unwrap_or(Value::Undefined), ctx.heap, items);
    super::native_call::run(step, ctx.heap)
}

pub fn error(args: &[Value], heap: &mut Heap) -> Value {
    construct(args, "Error", heap)
}

fn error_message_arg(args: &[Value]) -> String {
    args.first()
        .filter(|v| !matches!(v, Value::Undefined | Value::Null))
        .map(|v| v.to_string())
        .unwrap_or_default()
}

pub fn reference_error(args: &[Value], heap: &mut Heap) -> Value {
    construct(args, "ReferenceError", heap)
}

pub fn type_error(args: &[Value], heap: &mut Heap) -> Value {
    construct(args, "TypeError", heap)
}

pub fn range_error(args: &[Value], heap: &mut Heap) -> Value {
    construct(args, "RangeError", heap)
}

pub fn syntax_error(args: &[Value], heap: &mut Heap) -> Value {
    construct(args, "SyntaxError", heap)
}

pub fn uri_error(args: &[Value], heap: &mut Heap) -> Value {
    construct(args, "URIError", heap)
}

pub fn eval_error(args: &[Value], heap: &mut Heap) -> Value {
    construct(args, "EvalError", heap)
}

pub fn is_error(args: &[Value], heap: &mut Heap) -> Value {
    let result = match args.first() {
        Some(Value::Object(id)) => heap.is_error_object(*id),
        _ => false,
    };
    Value::Bool(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_made_natively_has_no_enumerable_own_property() {
        let mut heap = Heap::new();
        let Value::Object(id) = make_error(&mut heap, Some("m".into()), "Error") else { panic!() };
        assert!(heap.object_keys(id).is_empty());
        assert_eq!(heap.get_prop(id, "message").to_string(), "m");
    }

    #[test]
    fn error_constructor_sets_name_and_message() {
        let mut heap = Heap::new();
        let v = error(&[Value::String(JsStr::from("msg".to_string()))], &mut heap);
        if let Value::Object(id) = v {
            let name = heap.get_prop(id, "name");
            let msg = heap.get_prop(id, "message");
            assert!(matches!(name, Value::String(s) if s == "Error"));
            assert!(matches!(msg, Value::String(s) if s == "msg"));
        } else {
            panic!("expected Object");
        }
    }

    #[test]
    fn reference_error_sets_constructor() {
        let mut heap = Heap::new();
        let v = reference_error(&[Value::String(JsStr::from("x".to_string()))], &mut heap);
        if let Value::Object(id) = v {
            let ctor = heap.get_prop(id, "constructor");
            let ref_err = heap.intrinsic("ReferenceError");
            assert_eq!(ctor, ref_err);
        } else {
            panic!("expected Object");
        }
    }
}

/// An `AggregateError` holding `errors` (an array), as `Promise.any`
/// rejects with.
pub fn aggregate_error_value(heap: &mut Heap, errors: Value, message: &str) -> Value {
    let error = make_error(heap, Some(message.to_string()), "AggregateError");
    if let Value::Object(id) = error {
        heap.set_prop(id, "errors", errors);
    }
    error
}

/// `Error.prototype.toString()`: `name: message`, with a missing name read
/// as "Error" and a missing message as the empty string.
pub fn error_to_string(args: &[Value], heap: &mut Heap) -> Value {
    let Some(Value::Object(id)) = args.first() else {
        return Value::String(JsStr::from("[object Error]".to_string()));
    };
    let text = |v: Value, default: &str| match v {
        Value::Undefined => default.to_string(),
        Value::String(s) => s.into(),
        other => crate::runtime::builtins::to_prop_key_with_heap(&other, heap),
    };
    let name = text(heap.get_prop(*id, "name"), "Error");
    let message = text(heap.get_prop(*id, "message"), "");
    let out = if name.is_empty() {
        message
    } else if message.is_empty() {
        name
    } else {
        format!("{name}: {message}")
    };
    Value::String(out.into())
}
