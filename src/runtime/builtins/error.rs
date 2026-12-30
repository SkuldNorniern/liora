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

/// An error made by its constructor: the message as text, and `cause` when the options have one.
fn construct(args: &[Value], constructor_name: &str, heap: &mut Heap) -> Value {
    let (message, options) = (args.first(), args.get(1));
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
    let step = match args.get(1) {
        Some(value) if super::native_call::needs_to_primitive(value, ctx.heap) => {
            let mut args = args.to_vec();
            let value = args[1].clone();
            super::native_call::to_primitive(value, super::native_call::Hint::String, ctx.heap, Box::new(move |primitive, heap| {
                args[1] = primitive;
                aggregate_converted(&args, heap)
            }))
        }
        _ => aggregate_converted(args, ctx.heap),
    };
    super::native_call::run(step, ctx.heap)
}

fn aggregate_converted(args: &[Value], heap: &mut Heap) -> super::native_call::NativeStep {
    use super::native_call::NativeStep;
    if matches!(args.get(1), Some(Value::Symbol(_))) {
        return NativeStep::Throw(type_error(&[Value::String(JsStr::from("Cannot convert a Symbol value to a string".to_string()))], heap));
    }
    let message = args.get(1).filter(|value| !matches!(value, Value::Undefined)).map(|value| value.to_string());
    let error = make_error(heap, message, "AggregateError");
    if let (Value::Object(id), Some(Value::Object(options))) = (&error, args.get(2))
        && heap.object_has_property(*options, "cause")
    {
        let cause = heap.get_prop(*options, "cause");
        heap.define_own_data(*id, "cause", cause, super::super::heap::property_map::attr::WRITABLE | super::super::heap::property_map::attr::CONFIGURABLE);
    }
    let list = heap.alloc_array();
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
    super::native_call::for_each_value(args.first().cloned().unwrap_or(Value::Undefined), heap, items)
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

    #[test]
    fn error_constructor_converts_message_and_reads_cause_once() {
        let result = crate::driver::Driver::run(
            "function main() { var n = 0; var e = new Error({ toString() { n++; return 'm'; } }, { get cause() { n++; return 7; } }); var refused = 0; try { new Error(Symbol()); } catch (x) { refused = x instanceof TypeError ? 1 : 0; } return e.message === 'm' && e.cause === 7 && n === 2 && refused === 1 ? 1 : 0; }",
        )
        .expect("run");
        assert_eq!(result, 1);
    }

    #[test]
    fn error_to_string_reads_getters_and_rejects_primitives() {
        let result = crate::driver::Driver::run(
            "function main() { var f = Error.prototype.toString; var ok = f.call({ get name() { return 'N'; }, message: 'M' }) === 'N: M'; var refused = 0; try { f.call(1); } catch (x) { refused = x instanceof TypeError ? 1 : 0; } return ok && refused ? 1 : 0; }",
        )
        .expect("run");
        assert_eq!(result, 1);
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

const KINDS: [&str; 6] = ["Error", "ReferenceError", "TypeError", "RangeError", "SyntaxError", "URIError"];

/// `Error(message, options)` and its subclasses called from script: the message converts first
/// (it may run script and may refuse a Symbol), then `cause` is read from the options.
fn checked(args: &[Value], ctx: &mut BuiltinContext, kind: &str) -> Result<Value, BuiltinError> {
    let message = args.first().cloned().unwrap_or(Value::Undefined);
    let state = vec![args.get(1).cloned().unwrap_or(Value::Undefined), Value::String(JsStr::from(kind.to_string()))];
    let step = if super::native_call::is_object(&message) {
        super::native_call::to_primitive_with(message, super::native_call::Hint::String, ctx.heap, state, made)
    } else {
        made(state, message, ctx.heap)
    };
    super::native_call::run(step, ctx.heap)
}

fn made(state: Vec<Value>, message: Value, heap: &mut Heap) -> super::native_call::NativeStep {
    use super::native_call::NativeStep;
    if matches!(message, Value::Symbol(_)) {
        return NativeStep::Throw(type_error(&[Value::String(JsStr::from("Cannot convert a Symbol value to a string".to_string()))], heap));
    }
    let [options, Value::String(kind)] = <[Value; 2]>::try_from(state).unwrap_or_else(|_| unreachable!("two values are held")) else {
        return NativeStep::Done(Value::Undefined);
    };
    let text = (!matches!(message, Value::Undefined)).then(|| message.to_string());
    let error = make_error(heap, text, &kind.to_string());
    if !super::native_call::is_object(&options) {
        return NativeStep::Done(error);
    }
    if super::proxy::is_proxy_object(&options, heap)
        && let Some(has) = super::resolve("Reflect", "has")
    {
        let key = heap.property_key_value("cause");
        return NativeStep::call_with(Value::Builtin(has), Value::Undefined, vec![options.clone(), key], vec![error, options], |state, present, heap| {
            let [error, options] = <[Value; 2]>::try_from(state).unwrap_or_else(|_| unreachable!("two values are held"));
            if super::is_truthy(&present) { read_cause(error, options, heap) } else { NativeStep::Done(error) }
        });
    }
    if super::proxy::ordinary_has(&options, "cause", heap) { read_cause(error, options, heap) } else { NativeStep::Done(error) }
}

fn read_cause(error: Value, options: Value, heap: &mut Heap) -> super::native_call::NativeStep {
    super::native_call::get_with(options, "cause", heap, vec![error], |state, cause, heap| {
        let error = state.into_iter().next().unwrap_or(Value::Undefined);
        if let Value::Object(id) = &error {
            let attrs = crate::runtime::heap::property_map::attr::WRITABLE | crate::runtime::heap::property_map::attr::CONFIGURABLE;
            heap.define_own_data(*id, "cause", cause, attrs);
        }
        super::native_call::NativeStep::Done(error)
    }, |_, thrown, _| super::native_call::NativeStep::Throw(thrown))
}

macro_rules! checked_constructors {
    ($($function:ident => $kind:expr),*) => {
        $(pub fn $function(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
            checked(args, ctx, KINDS[$kind])
        })*
    };
}

checked_constructors!(error_checked => 0, reference_error_checked => 1, type_error_checked => 2, range_error_checked => 3, syntax_error_checked => 4, uri_error_checked => 5);

pub fn eval_error_checked(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    checked(args, ctx, "EvalError")
}

fn text_of(primitive: &Value, heap: &mut Heap) -> Result<String, Value> {
    match primitive {
        Value::Symbol(_) => Err(type_error(&[Value::String(JsStr::from("Cannot convert a Symbol value to a string".to_string()))], heap)),
        other => Ok(other.to_string().to_string()),
    }
}

fn read_error_field(state: Vec<Value>, field: &str, heap: &mut Heap, then: super::native_call::Resume) -> super::native_call::NativeStep {
    let this = state.first().cloned().unwrap_or(Value::Undefined);
    super::native_call::get_with(this, field, heap, state, then, |_, thrown, _| super::native_call::NativeStep::Throw(thrown))
}

fn converted(value: Value, default: &str, state: Vec<Value>, heap: &mut Heap, then: super::native_call::Resume) -> super::native_call::NativeStep {
    match value {
        Value::Undefined => then(state, Value::String(JsStr::from(default.to_string())), heap),
        value if super::native_call::is_object(&value) => super::native_call::to_primitive_with(value, super::native_call::Hint::String, heap, state, then),
        value => then(state, value, heap),
    }
}

fn name_read(state: Vec<Value>, name: Value, heap: &mut Heap) -> super::native_call::NativeStep {
    converted(name, "Error", state, heap, name_converted)
}

fn name_converted(mut state: Vec<Value>, name: Value, heap: &mut Heap) -> super::native_call::NativeStep {
    match text_of(&name, heap) {
        Ok(text) => {
            state.push(Value::String(JsStr::from(text)));
            read_error_field(state, "message", heap, message_read)
        }
        Err(thrown) => super::native_call::NativeStep::Throw(thrown),
    }
}

fn message_read(state: Vec<Value>, message: Value, heap: &mut Heap) -> super::native_call::NativeStep {
    converted(message, "", state, heap, message_converted)
}

fn message_converted(state: Vec<Value>, message: Value, heap: &mut Heap) -> super::native_call::NativeStep {
    let message = match text_of(&message, heap) {
        Ok(text) => text,
        Err(thrown) => return super::native_call::NativeStep::Throw(thrown),
    };
    let name = state.get(1).map(|name| name.to_string().to_string()).unwrap_or_default();
    let text = if name.is_empty() {
        message
    } else if message.is_empty() {
        name
    } else {
        format!("{name}: {message}")
    };
    super::native_call::NativeStep::Done(Value::String(JsStr::from(text)))
}

/// `Error.prototype.toString`: the `name` and `message` of any object, read through getters and
/// converted to text.
pub fn error_to_string_checked(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let this = args.first().cloned().unwrap_or(Value::Undefined);
    if !super::native_call::is_object(&this) {
        return Err(BuiltinError::Throw(type_error(&[Value::String(JsStr::from("Error.prototype.toString requires that 'this' be an Object".to_string()))], ctx.heap)));
    }
    let step = read_error_field(vec![this], "name", ctx.heap, name_read);
    super::native_call::run(step, ctx.heap)
}
