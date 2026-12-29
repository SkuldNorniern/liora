use super::is_truthy;
use crate::runtime::{Heap, Value};

pub fn boolean(args: &[Value], _heap: &mut Heap) -> Value {
    let b = args.first().map(is_truthy).unwrap_or(false);
    Value::Bool(b)
}

fn this_boolean(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<bool, super::BuiltinError> {
    let primitive = match args.first() {
        Some(Value::Object(id)) => ctx.heap.wrapped_primitive(*id),
        other => other.cloned(),
    };
    match primitive {
        Some(Value::Bool(value)) => Ok(value),
        _ => {
            let message = Value::String(crate::runtime::JsStr::from("Boolean.prototype method called on a non-boolean receiver".to_string()));
            Err(super::BuiltinError::Throw(super::error::type_error(&[message], ctx.heap)))
        }
    }
}

pub fn to_string(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    let value = this_boolean(args, ctx)?;
    Ok(Value::String(crate::runtime::JsStr::from(if value { "true" } else { "false" }.to_string())))
}

pub fn value_of(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    this_boolean(args, ctx).map(Value::Bool)
}
