//! `Array.prototype` methods applied to array-likes (`arguments`, DOM
//! lists, `{length: 2, 0: 'a', 1: 'b'}`), as `Array.prototype.slice.call(x)`
//! does. The elements are copied into a temporary array, the array method
//! runs on it, and methods that mutate write the elements and `length`
//! back.

use super::{BUILTINS, Builtin, BuiltinContext, BuiltinError, error, to_number};
use crate::runtime::{Heap, Value};
use std::sync::OnceLock;

/// Array-likes longer than this are not copied.
const MAX_LENGTH: usize = 1 << 24;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Reads,
    Mutates,
}

fn kind_of(index: usize) -> Option<Kind> {
    static KINDS: OnceLock<Vec<Option<Kind>>> = OnceLock::new();
    KINDS
        .get_or_init(|| {
            BUILTINS
                .iter()
                .map(|def| {
                    if def.category != "Array" {
                        return None;
                    }
                    match def.name {
                        "push" | "pop" | "shift" | "unshift" | "reverse" | "splice" | "fill" | "copyWithin" => Some(Kind::Mutates),
                        "slice" | "concat" | "indexOf" | "lastIndexOf" | "includes" | "join" | "toString" | "at" | "flat"
                        | "toReversed" | "toSpliced" | "with" | "keys" | "values" | "entries" | "toLocaleString" => Some(Kind::Reads),
                        _ => None,
                    }
                })
                .collect()
        })
        .get(index)
        .copied()
        .flatten()
}

/// Runs builtin `index` on an array-like receiver, when it is one of the
/// generic array methods; `None` otherwise.
pub(super) fn call(index: usize, args: &[Value], ctx: &mut BuiltinContext) -> Option<Result<Value, BuiltinError>> {
    if let Some(Value::String(text)) = args.first() {
        // Strings are read-only array-likes: only the reading methods apply.
        // indexOf, lastIndexOf and includes stay on the string path: method
        // calls on strings are lowered to these builtins and search the text.
        if kind_of(index)? != Kind::Reads || matches!(BUILTINS[index].name, "indexOf" | "lastIndexOf" | "includes") {
            return None;
        }
        let heap: &mut Heap = ctx.heap;
        let temp = heap.alloc_array();
        heap.array_splice(temp, text.chars().map(|c| Value::String(c.to_string())).collect());
        let mut call_args = args.to_vec();
        call_args[0] = Value::Array(temp);
        return Some(BUILTINS[index].entry.call(&call_args, ctx));
    }
    let Some(Value::Object(object)) = args.first() else { return None };
    let kind = kind_of(index)?;
    let object = *object;
    Some(run(index, object, kind, args, ctx))
}

fn run(index: usize, object: usize, kind: Kind, args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let heap: &mut Heap = ctx.heap;
    let length = to_number(&heap.get_prop(object, "length"));
    let length = if length.is_finite() && length > 0.0 { length.trunc() as usize } else { 0 };
    if length > MAX_LENGTH {
        return Err(BuiltinError::Throw(error::range_error(&[Value::String("array-like object is too long".to_string())], heap)));
    }
    let values: Vec<Value> = (0..length).map(|i| heap.get_prop(object, &i.to_string())).collect();
    let temp = heap.alloc_array();
    heap.array_splice(temp, values);
    let mut call_args = args.to_vec();
    call_args[0] = Value::Array(temp);
    let result = BUILTINS[index].entry.call(&call_args, ctx)?;
    let heap: &mut Heap = ctx.heap;
    if kind == Kind::Mutates {
        let after = heap.array_elements(temp).map(<[Value]>::to_vec).unwrap_or_default();
        for (i, value) in after.iter().enumerate() {
            heap.set_prop(object, &i.to_string(), value.clone());
        }
        for i in after.len()..length {
            heap.delete_prop(object, &i.to_string());
        }
        heap.set_prop(object, "length", i32::try_from(after.len()).map(Value::Int).unwrap_or(Value::Number(after.len() as f64)));
    }
    // Methods that return their receiver return the array-like itself.
    Ok(if result == Value::Array(temp) { Value::Object(object) } else { result })
}
