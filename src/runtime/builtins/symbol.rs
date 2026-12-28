//! Symbol builtin: Symbol(description?), Symbol.for(key), Symbol.keyFor(sym).
use crate::runtime::JsStr;

use crate::runtime::{Heap, Value};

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

pub fn symbol_for(args: &[Value], heap: &mut Heap) -> Value {
    let key = args
        .first()
        .map(super::to_prop_key)
        .unwrap_or_default();
    let id = heap.symbol_for(&key);
    Value::Symbol(id)
}

pub fn symbol_key_for(args: &[Value], heap: &mut Heap) -> Value {
    let sym = args.first();
    let id = match sym {
        Some(Value::Symbol(sid)) => *sid,
        _ => return Value::Undefined,
    };
    heap.symbol_key_for(id)
        .map(|s| Value::String(JsStr::from_carrier(s)))
        .unwrap_or(Value::Undefined)
}

/// `Symbol.prototype.toString`: `Symbol(description)`.
pub fn symbol_to_string(args: &[Value], heap: &mut Heap) -> Value {
    match args.first() {
        Some(Value::Symbol(id)) => {
            Value::String(JsStr::from("Symbol(").append(&JsStr::from_carrier(heap.symbol_description(*id).unwrap_or_default())).append_str(")"))
        }
        _ => Value::String(JsStr::from("Symbol()".to_string())),
    }
}

/// `Symbol.prototype.valueOf`: the symbol itself.
pub fn symbol_value_of(args: &[Value], _heap: &mut Heap) -> Value {
    args.first().cloned().unwrap_or(Value::Undefined)
}
