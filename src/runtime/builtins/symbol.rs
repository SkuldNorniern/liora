//! Symbol builtin: Symbol(description?), Symbol.for(key), Symbol.keyFor(sym).
use crate::runtime::JsStr;

use crate::runtime::{Heap, Value};

/// `Symbol(description)`: not a constructor, and the description is converted to text first.
pub fn create(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    if ctx.heap.constructing_builtin {
        return Err(super::BuiltinError::Throw(super::error::type_error(&[Value::String(JsStr::from("Symbol is not a constructor".to_string()))], ctx.heap)));
    }
    super::native_call::with_primitive_at(args, 0, super::native_call::Hint::String, from_primitive, ctx)
}

fn from_primitive(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    if matches!(args.first(), Some(Value::Symbol(_))) {
        return Err(super::BuiltinError::Throw(super::error::type_error(&[Value::String(JsStr::from("Cannot convert a Symbol value to a string".to_string()))], ctx.heap)));
    }
    Ok(symbol(args, ctx.heap))
}

pub fn symbol(args: &[Value], heap: &mut Heap) -> Value {
    let desc = args.first().and_then(|v| {
        if v == &Value::Undefined {
            None
        } else {
            Some(super::to_prop_key(v))
        }
    });
    let id = heap.alloc_user_symbol(desc);
    Value::Symbol(id)
}

fn type_error(ctx: &mut super::BuiltinContext, message: &str) -> super::BuiltinError {
    super::BuiltinError::Throw(super::error::type_error(&[Value::String(JsStr::from(message.to_string()))], ctx.heap))
}

/// `Symbol.for(key)`: the key is converted to text first.
pub fn symbol_for(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    super::native_call::with_primitive_at(args, 0, super::native_call::Hint::String, for_text, ctx)
}

fn for_text(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    let key = match args.first() {
        Some(Value::Symbol(_)) => return Err(type_error(ctx, "Cannot convert a Symbol value to a string")),
        Some(value) => super::to_prop_key(value),
        None => "undefined".to_string(),
    };
    Ok(Value::Symbol(ctx.heap.symbol_for(&key)))
}

pub fn symbol_key_for(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    let Some(Value::Symbol(id)) = args.first() else {
        return Err(type_error(ctx, "Symbol.keyFor requires a symbol"));
    };
    Ok(ctx.heap.symbol_key_for(*id).map(|text| Value::String(JsStr::from_carrier(text))).unwrap_or(Value::Undefined))
}

/// The symbol a method was called on: the primitive, or the one a wrapper holds.
fn this_symbol(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<usize, super::BuiltinError> {
    let found = match args.first() {
        Some(Value::Symbol(id)) => Some(*id),
        Some(Value::Object(object)) => match ctx.heap.wrapped_primitive(*object) {
            Some(Value::Symbol(id)) => Some(id),
            _ => None,
        },
        _ => None,
    };
    found.ok_or_else(|| type_error(ctx, "Symbol method called on incompatible receiver"))
}

/// `Symbol.prototype.toString`: `Symbol(description)`.
pub fn symbol_to_string(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    let id = this_symbol(args, ctx)?;
    Ok(Value::String(JsStr::from("Symbol(").append(&JsStr::from_carrier(ctx.heap.symbol_description(id).unwrap_or_default())).append_str(")")))
}

/// `Symbol.prototype.valueOf` and `[Symbol.toPrimitive]`: the symbol itself.
pub fn symbol_value_of(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    this_symbol(args, ctx).map(Value::Symbol)
}

pub fn symbol_description(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    let id = this_symbol(args, ctx)?;
    Ok(ctx.heap.symbol_description(id).map(|text| Value::String(JsStr::from_carrier(text))).unwrap_or(Value::Undefined))
}
