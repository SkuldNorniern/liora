//! SetFunctionName for the names only known when the code runs: computed keys.

use super::{BuiltinContext, BuiltinError};
use crate::runtime::{JsStr, Value};

/// `(function, key, prefix)`: names `function` after `key` and gives it back.
pub fn set_function_name(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let function = args.first().cloned().unwrap_or(Value::Undefined);
    let key = args.get(1).cloned().unwrap_or(Value::Undefined);
    let prefix = match args.get(2) {
        Some(Value::String(text)) => text.clone(),
        _ => JsStr::from(String::new()),
    };
    let name = match &key {
        Value::Symbol(id) => match ctx.heap.symbol_description(*id) {
            Some(description) => JsStr::from(format!("[{description}]")),
            None => JsStr::from(String::new()),
        },
        Value::String(text) => text.clone(),
        other => JsStr::from_carrier(&super::to_prop_key_with_heap(other, ctx.heap)),
    };
    let name = if prefix.units() == 0 { name } else { prefix.append(&name) };
    match function {
        Value::DynamicFunction(index) => ctx.heap.set_dynamic_function_prop(index, "name", Value::String(name)),
        Value::Function(index) => ctx.heap.set_function_prop(index, "name", Value::String(name)),
        _ => {}
    }
    Ok(function)
}
