use crate::runtime::js_str::{DEEPEST, JsStr, TextBuilder, refuse_depth};
use super::{strict_eq, to_number};
use crate::runtime::{Heap, Value};

pub fn push(args: &[Value], heap: &mut Heap) -> Value {
    let (arr, vals) = match args.split_first() {
        Some(p) => p,
        None => return Value::Undefined,
    };
    let arr_id = match arr {
        Value::Array(id) => *id,
        _ => return Value::Undefined,
    };
    let new_len = heap.array_push_values(arr_id, vals);
    Value::Int(new_len)
}

/// A mutating method on an array whose `length` cannot be written throws before it changes anything.
fn length_locked(args: &[Value], method: &str, ctx: &mut super::BuiltinContext) -> Result<(), super::BuiltinError> {
    if let Some(Value::Array(id)) = args.first()
        && !ctx.heap.array_attrs_is_empty()
        && !ctx.heap.array_length_writable(*id)
    {
        let message = format!("Cannot assign to read only property 'length' of object in Array.prototype.{method}");
        return Err(super::BuiltinError::Throw(super::error::type_error(&[Value::String(JsStr::from(message))], ctx.heap)));
    }
    Ok(())
}

pub fn push_checked(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    length_locked(args, "push", ctx)?;
    Ok(push(args, ctx.heap))
}

pub fn pop_checked(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    length_locked(args, "pop", ctx)?;
    Ok(pop(args, ctx.heap))
}

pub fn shift_checked(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    length_locked(args, "shift", ctx)?;
    Ok(shift(args, ctx.heap))
}

pub fn unshift_checked(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    length_locked(args, "unshift", ctx)?;
    Ok(unshift(args, ctx.heap))
}

pub fn pop(args: &[Value], heap: &mut Heap) -> Value {
    let arr = match args.first() {
        Some(v) => v,
        None => return Value::Undefined,
    };
    match arr {
        Value::Array(id) => heap.array_pop(*id),
        _ => Value::Undefined,
    }
}

pub fn shift(args: &[Value], heap: &mut Heap) -> Value {
    match args.first() {
        Some(Value::Array(id)) => heap.array_shift(*id),
        _ => Value::Undefined,
    }
}

pub fn unshift(args: &[Value], heap: &mut Heap) -> Value {
    let new_len = match args.first() {
        Some(Value::Array(id)) => heap.array_unshift(*id, &args[1..]),
        _ => 0,
    };
    Value::Int(new_len)
}

pub fn is_array(args: &[Value], heap: &mut Heap) -> Value {
    let mut value = args.first().cloned();
    while let Some(Value::Object(id)) = value {
        value = if heap.is_proxy_object(id) { heap.proxy_target_value(id) } else { None };
    }
    Value::Bool(matches!(value, Some(Value::Array(id)) if !heap.is_list(id)))
}

pub fn at(args: &[Value], heap: &mut Heap) -> Value {
    let arr = match args.first() {
        Some(Value::Array(id)) => *id,
        _ => return Value::Undefined,
    };
    let len = heap.array_len(arr);
    let idx = match args.get(1) {
        Some(v) => super::to_number(v),
        None => return Value::Undefined,
    };
    let i = if idx.is_nan() || idx.is_infinite() {
        0
    } else {
        idx as i32
    };
    let resolved = if i < 0 { len as i32 + i } else { i };
    if resolved < 0 || resolved as usize >= len {
        return Value::Undefined;
    }
    let key = resolved.to_string();
    heap.get_array_prop(arr, &key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Heap;

    #[test]
    fn includes_matches_nan_with_same_value_zero() {
        let mut heap = Heap::new();
        let arr = heap.alloc_array();
        heap.array_push(arr, Value::Number(f64::NAN));
        let args = [Value::Array(arr), Value::Number(f64::NAN)];
        assert_eq!(includes(&args, &mut heap), Value::Bool(true));
        let missing = [Value::Array(arr), Value::Int(1)];
        assert_eq!(includes(&missing, &mut heap), Value::Bool(false));
    }

    #[test]
    fn at_returns_element_at_index() {
        let mut heap = Heap::new();
        let arr_id = heap.alloc_array();
        heap.array_push(arr_id, Value::Int(10));
        heap.array_push(arr_id, Value::Int(20));
        heap.array_push(arr_id, Value::Int(30));
        let args = [Value::Array(arr_id), Value::Int(1)];
        let result = at(&args, &mut heap);
        assert_eq!(result, Value::Int(20));
    }

    #[test]
    fn at_negative_index() {
        let mut heap = Heap::new();
        let arr_id = heap.alloc_array();
        heap.array_push(arr_id, Value::Int(10));
        heap.array_push(arr_id, Value::Int(20));
        let args = [Value::Array(arr_id), Value::Int(-1)];
        let result = at(&args, &mut heap);
        assert_eq!(result, Value::Int(20));
    }

    #[test]
    fn to_reversed_returns_new_array() {
        let mut heap = Heap::new();
        let arr_id = heap.alloc_array();
        heap.array_push(arr_id, Value::Int(1));
        heap.array_push(arr_id, Value::Int(2));
        heap.array_push(arr_id, Value::Int(3));
        let result = to_reversed(&[Value::Array(arr_id)], &mut heap);
        if let Value::Array(new_id) = result {
            let elems = heap.array_elements(new_id).unwrap();
            assert_eq!(elems.len(), 3);
            assert_eq!(elems[0], Value::Int(3));
            assert_eq!(elems[1], Value::Int(2));
            assert_eq!(elems[2], Value::Int(1));
        } else {
            panic!("expected Array");
        }
    }

    #[test]
    fn array_with_replaces_index() {
        let mut heap = Heap::new();
        let arr_id = heap.alloc_array();
        heap.array_push(arr_id, Value::Int(10));
        heap.array_push(arr_id, Value::Int(20));
        heap.array_push(arr_id, Value::Int(30));
        let result = array_with(
            &[Value::Array(arr_id), Value::Int(1), Value::Int(99)],
            &mut heap,
        );
        if let Value::Array(new_id) = result {
            let elems = heap.array_elements(new_id).unwrap();
            assert_eq!(elems[0], Value::Int(10));
            assert_eq!(elems[1], Value::Int(99));
            assert_eq!(elems[2], Value::Int(30));
        } else {
            panic!("expected Array");
        }
    }
}

pub fn fill(args: &[Value], heap: &mut Heap) -> Value {
    let arr = match args.first() {
        Some(Value::Array(id)) => *id,
        _ => return Value::Undefined,
    };
    let value = args.get(1).cloned().unwrap_or(Value::Undefined);
    let len = heap.array_elements(arr).map(|e| e.len()).unwrap_or(0);
    let start = args
        .get(2)
        .map(super::to_number)
        .map(|n| {
            if n.is_nan() || n < 0.0 {
                0
            } else {
                (n as usize).min(len)
            }
        })
        .unwrap_or(0);
    let end = args
        .get(3)
        .map(super::to_number)
        .map(|n| {
            if n.is_nan() || n < 0.0 {
                len
            } else {
                (n as usize).min(len)
            }
        })
        .unwrap_or(len);
    heap.array_fill(arr, value, start, end);
    Value::Array(arr)
}

pub fn reverse(args: &[Value], heap: &mut Heap) -> Value {
    if let Some(Value::Array(id)) = args.first() {
        heap.array_reverse(*id);
        Value::Array(*id)
    } else {
        Value::Undefined
    }
}

pub fn to_reversed(args: &[Value], heap: &mut Heap) -> Value {
    let receiver = match args.first() {
        Some(Value::Array(id)) => *id,
        _ => return Value::Undefined,
    };
    let elements: Vec<Value> = heap
        .array_elements(receiver)
        .map(|e| e.to_vec())
        .unwrap_or_default();
    let mut reversed: Vec<Value> = elements.to_vec();
    reversed.reverse();
    let new_id = heap.alloc_array();
    for v in reversed {
        heap.array_push(new_id, v);
    }
    Value::Array(new_id)
}

pub fn to_sorted(args: &[Value], heap: &mut Heap) -> Value {
    let receiver = match args.first() {
        Some(Value::Array(id)) => *id,
        _ => return Value::Undefined,
    };
    let elements: Vec<Value> = heap
        .array_elements(receiver)
        .map(|e| e.to_vec())
        .unwrap_or_default();
    let mut sorted: Vec<Value> = elements.to_vec();
    sorted.sort_by_key(|a| a.to_string());
    let new_id = heap.alloc_array();
    for v in sorted {
        heap.array_push(new_id, v);
    }
    Value::Array(new_id)
}

pub fn to_spliced(args: &[Value], heap: &mut Heap) -> Value {
    let receiver = match args.first() {
        Some(Value::Array(id)) => *id,
        _ => return Value::Undefined,
    };
    let elements: Vec<Value> = heap
        .array_elements(receiver)
        .map(|e| e.to_vec())
        .unwrap_or_default();
    let len = elements.len() as i32;
    let start = args
        .get(1)
        .map(super::to_number)
        .map(|n| {
            if n.is_nan() || n.is_infinite() {
                0
            } else {
                let k = n as i32;
                if k < 0 { (len + k).max(0) } else { k.min(len) }
            }
        })
        .unwrap_or(0)
        .max(0) as usize;
    let delete_count = args
        .get(2)
        .map(super::to_number)
        .map(|n| {
            if n.is_nan() || n < 0.0 {
                0
            } else {
                n.min((len - start as i32).max(0) as f64) as i32
            }
        })
        .unwrap_or((len - start as i32).max(0))
        .max(0) as usize;
    let mut new_elements: Vec<Value> = elements[..start].to_vec();
    for v in args.iter().skip(3) {
        new_elements.push(v.clone());
    }
    if start + delete_count < elements.len() {
        new_elements.extend(elements[start + delete_count..].iter().cloned());
    }
    let new_id = heap.alloc_array();
    for v in new_elements {
        heap.array_push(new_id, v);
    }
    Value::Array(new_id)
}

pub fn array_with(args: &[Value], heap: &mut Heap) -> Value {
    let receiver = match args.first() {
        Some(Value::Array(id)) => *id,
        _ => return Value::Undefined,
    };
    let index = match args.get(1) {
        Some(v) => super::to_number(v),
        None => return Value::Undefined,
    };
    let value = match args.get(2) {
        Some(v) => v.clone(),
        None => return Value::Undefined,
    };
    let elements: Vec<Value> = heap
        .array_elements(receiver)
        .map(|e| e.to_vec())
        .unwrap_or_default();
    let len = elements.len() as i32;
    let relative_index = if index.is_nan() || index.is_infinite() {
        0
    } else {
        index as i32
    };
    let actual_index = if relative_index < 0 {
        (len + relative_index).max(0)
    } else {
        relative_index.min(len)
    } as usize;
    let mut new_elements: Vec<Value> = elements.to_vec();
    if actual_index < new_elements.len() {
        new_elements[actual_index] = value;
    } else {
        while new_elements.len() < actual_index {
            new_elements.push(Value::Undefined);
        }
        new_elements.push(value);
    }
    let new_id = heap.alloc_array();
    for v in new_elements {
        heap.array_push(new_id, v);
    }
    Value::Array(new_id)
}

/// `slice` on an array subclass instance: the result keeps the subclass
/// (approximating its species).
pub fn slice_keeping_subclass(args: &[Value], heap: &mut Heap) -> Value {
    let result = slice(args, heap);
    if let Some(receiver) = args.first() {
        heap.inherit_exotic_prototype(receiver, &result);
    }
    result
}

/// `concat` on an array subclass instance: the result keeps the subclass.
pub fn concat_keeping_subclass(args: &[Value], heap: &mut Heap) -> Value {
    let result = concat(args, heap);
    if let Some(receiver) = args.first() {
        heap.inherit_exotic_prototype(receiver, &result);
    }
    result
}

pub fn slice(args: &[Value], heap: &mut Heap) -> Value {
    let receiver = match args.first() {
        Some(v) => v,
        None => return Value::Undefined,
    };
    let start_val = args.get(1);
    let end_val = args.get(2);
    if let Value::String(s) = receiver {
        let len = s.len() as i32;
        let start = start_val
            .map(|v| {
                let n = to_number(v) as i32;
                if n < 0 { (len + n).max(0) } else { n.min(len) }
            })
            .unwrap_or(0) as usize;
        let end = end_val
            .map(|v| {
                let n = to_number(v);
                if n.is_nan() || n.is_infinite() {
                    len
                } else {
                    let n = n as i32;
                    if n < 0 { (len + n).max(0) } else { n.min(len) }
                }
            })
            .unwrap_or(len) as usize;
        let end = end.max(start);
        Value::String(JsStr::from(s[start..end].to_string()))
    } else if let Value::Array(id) = receiver {
        let elements: Vec<Value> = heap
            .array_elements(*id)
            .map(|s| s.to_vec())
            .unwrap_or_default();
        let len = elements.len() as f64;
        // A relative index: negative counts back from the end.
        let relative = |v: &Value, default: f64| -> usize {
            let n = to_number(v);
            let n = if n.is_nan() { 0.0 } else { n.trunc() };
            let n = if matches!(v, Value::Undefined) { default } else { n };
            (if n < 0.0 { (len + n).max(0.0) } else { n.min(len) }) as usize
        };
        let start = start_val.map(|v| relative(v, 0.0)).unwrap_or(0);
        let end = end_val.map(|v| relative(v, len)).unwrap_or(len as usize);
        let end = end.max(start);
        let new_id = heap.alloc_array();
        for i in start..end {
            if let Some(v) = elements.get(i) {
                heap.array_push(new_id, v.clone());
            }
        }
        Value::Array(new_id)
    } else {
        // A generic receiver: an array-like object contributes its indexed
        // properties; other primitives have no elements.
        let elements: Vec<Value> = match receiver {
            Value::Object(id) => {
                let len = to_number(&heap.get_prop(*id, "length"));
                let len = if len.is_nan() { 0 } else { len.trunc().max(0.0) as usize };
                (0..len).map(|i| heap.get_prop(*id, &i.to_string())).collect()
            }
            _ => Vec::new(),
        };
        let len = elements.len() as f64;
        let relative = |v: &Value, default: f64| -> usize {
            let n = to_number(v);
            let n = if n.is_nan() { 0.0 } else { n.trunc() };
            let n = if matches!(v, Value::Undefined) { default } else { n };
            (if n < 0.0 { (len + n).max(0.0) } else { n.min(len) }) as usize
        };
        let start = start_val.map(|v| relative(v, 0.0)).unwrap_or(0);
        let end = end_val.map(|v| relative(v, len)).unwrap_or(len as usize).max(start);
        let new_id = heap.alloc_array();
        for v in &elements[start..end] {
            heap.array_push(new_id, v.clone());
        }
        Value::Array(new_id)
    }
}

pub fn concat(args: &[Value], heap: &mut Heap) -> Value {
    let receiver = match args.first() {
        Some(v) => v,
        None => return Value::Undefined,
    };
    if let Value::String(s) = receiver {
        let mut out = s.to_string();
        for v in args.iter().skip(1) {
            out.push_str(&v.to_string());
        }
        Value::String(JsStr::from(out))
    } else if let Value::Array(arr_id) = receiver {
        // (value, is_hole): concat keeps the holes of each operand as holes.
        let mut to_push: Vec<(Value, bool)> = Vec::new();
        let push_from = |heap: &Heap, id: usize, out: &mut Vec<(Value, bool)>| {
            let len = heap.array_len(id);
            for i in 0..len {
                let hole = heap.array_is_hole(id, i);
                let value = heap.array_elements(id).and_then(|e| e.get(i).cloned()).unwrap_or(Value::Undefined);
                out.push((value, hole));
            }
        };
        push_from(heap, *arr_id, &mut to_push);
        for v in args.iter().skip(1) {
            let spreadable = match v {
                Value::Array(id) => heap.get_array_prop(*id, "Symbol.isConcatSpreadable"),
                Value::Object(id) => heap.get_prop(*id, "Symbol.isConcatSpreadable"),
                _ => Value::Undefined,
            };
            if let Value::Array(id) = v
                && ((spreadable == Value::Undefined && !heap.is_list(*id)) || super::is_truthy(&spreadable))
            {
                push_from(heap, *id, &mut to_push);
            } else if let Value::Object(id) = v
                && super::is_truthy(&spreadable)
            {
                let length = super::to_number(&heap.get_prop(*id, "length"));
                for index in 0..if length > 0.0 { length.min(1e7) as usize } else { 0 } {
                    let key = index.to_string();
                    to_push.push((heap.get_prop(*id, &key), !heap.object_has_property(*id, &key)));
                }
            } else {
                to_push.push((v.clone(), false));
            }
        }
        let new_id = heap.alloc_array();
        for (index, (v, hole)) in to_push.into_iter().enumerate() {
            heap.array_push(new_id, v);
            if hole {
                heap.array_mark_hole(new_id, index);
            }
        }
        Value::Array(new_id)
    } else {
        Value::Undefined
    }
}

pub(super) fn same_value_zero(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) if x.is_nan() && y.is_nan() => true,
        _ => strict_eq(a, b),
    }
}

fn index_of_impl(args: &[Value], heap: &Heap) -> Value {
    let receiver = match args.first() {
        Some(v) => v,
        None => return Value::Int(-1),
    };
    let search = args.get(1).cloned().unwrap_or(Value::Undefined);
    let from_val = args.get(2);
    let idx = if let Value::String(s) = receiver {
        let len = s.units() as f64;
        let from = from_val.map_or(0.0, |v| to_number(v).trunc().clamp(0.0, len));
        s.find_units(&search.to_string(), if from.is_nan() { 0 } else { from as usize }).map_or(-1, |i| i as i32)
    } else if let Value::Array(id) = receiver {
        let elements: Vec<Value> = heap
            .array_elements(*id)
            .map(|s| s.to_vec())
            .unwrap_or_default();
        let from = from_val
            .map(|v| {
                let n = to_number(v) as i32;
                if n < 0 {
                    ((elements.len() as i32) + n).max(0) as usize
                } else {
                    n.min(elements.len() as i32) as usize
                }
            })
            .unwrap_or(0);
        let mut found = -1i32;
        for (i, v) in elements.iter().skip(from).enumerate() {
            if strict_eq(v, &search) && !heap.array_is_hole(*id, from + i) {
                found = (from + i) as i32;
                break;
            }
        }
        found
    } else {
        -1
    };
    Value::Int(idx)
}

pub fn index_of(args: &[Value], heap: &mut Heap) -> Value {
    index_of_impl(args, heap)
}

fn last_index_of_impl(args: &[Value], heap: &Heap) -> Value {
    let receiver = match args.first() {
        Some(v) => v,
        None => return Value::Int(-1),
    };
    let search = args.get(1).cloned().unwrap_or(Value::Undefined);
    let from_val = args.get(2);
    let idx = if let Value::String(s) = receiver {
        let from = from_val.map_or(f64::NAN, to_number);
        let from = if from.is_nan() { s.units() } else { from.clamp(0.0, s.units() as f64) as usize };
        s.rfind_units(&search.to_string(), from).map_or(-1, |i| i as i32)
    } else if let Value::Array(id) = receiver {
        let elements: Vec<Value> = heap
            .array_elements(*id)
            .map(|s| s.to_vec())
            .unwrap_or_default();
        let len = elements.len() as f64;
        // One past the last index to look at.
        let from = from_val.map_or(len, |v| {
            let n = to_number(v).trunc();
            let n = if n.is_nan() { 0.0 } else { n };
            if n < 0.0 { (len + n + 1.0).max(0.0) } else { (n + 1.0).min(len) }
        });
        let mut found = -1i32;
        for (i, v) in elements.iter().take(from as usize).enumerate().rev() {
            if strict_eq(v, &search) && !heap.array_is_hole(*id, i) {
                found = i as i32;
                break;
            }
        }
        found
    } else {
        -1
    };
    Value::Int(idx)
}

pub fn last_index_of(args: &[Value], heap: &mut Heap) -> Value {
    last_index_of_impl(args, heap)
}

pub fn includes(args: &[Value], heap: &mut Heap) -> Value {
    if let Some(Value::Array(id)) = args.first() {
        // includes uses SameValueZero, so NaN matches NaN.
        let elements = heap.array_elements(*id).map(|s| s.to_vec()).unwrap_or_default();
        let search = args.get(1).cloned().unwrap_or(Value::Undefined);
        let from = args.get(2).map_or(0, |v| {
            let n = to_number(v) as i32;
            if n < 0 {
                ((elements.len() as i32) + n).max(0) as usize
            } else {
                n.min(elements.len() as i32) as usize
            }
        });
        let found = elements.iter().skip(from).any(|v| same_value_zero(v, &search));
        return Value::Bool(found);
    }
    let idx_val = index_of_impl(args, heap);
    let found = match idx_val {
        Value::Int(n) => n >= 0,
        _ => false,
    };
    Value::Bool(found)
}

pub fn join(args: &[Value], heap: &mut Heap) -> Value {
    let arr = match args.first() {
        Some(v) => v,
        None => return Value::Undefined,
    };
    let sep = match args.get(1) {
        None | Some(Value::Undefined) => ",".to_string(),
        Some(v) => v.to_string(),
    };
    let Value::Array(id) = arr else {
        return Value::Undefined;
    };
    let mut text = TextBuilder::default();
    join_elements(heap, *id, &sep, &mut Vec::new(), &mut text);
    Value::String(JsStr::from(text.finish()))
}

/// Whether joining the array runs no script: it holds primitives and arrays of them.
pub(crate) fn joins_natively(heap: &Heap, id: usize) -> bool {
    fn plain(heap: &Heap, id: usize, open: &mut Vec<usize>) -> bool {
        // Joining says that it is too deep.
        if open.len() > DEEPEST || open.contains(&id) {
            return true;
        }
        open.push(id);
        let all = heap.array_elements(id).unwrap_or(&[]).iter().all(|value| match value {
            Value::Array(inner) => heap.exotic_prototype(value).is_none() && plain(heap, *inner, open),
            Value::Undefined | Value::Null | Value::Bool(_) | Value::Int(_) | Value::Number(_) | Value::String(_) | Value::BigInt(_) => true,
            _ => false,
        });
        open.pop();
        all
    }
    plain(heap, id, &mut Vec::new())
}

/// `join`: `undefined` and `null` are empty, nested arrays join with
/// commas, and an array met again inside itself is empty (no cycles).
pub(crate) fn join_elements(heap: &Heap, id: usize, sep: &str, open: &mut Vec<usize>, text: &mut TextBuilder) {
    if open.len() > DEEPEST {
        refuse_depth();
        return;
    }
    if open.contains(&id) {
        return;
    }
    open.push(id);
    for (index, value) in heap.array_elements(id).unwrap_or(&[]).iter().enumerate() {
        if text.is_full() {
            break;
        }
        if index > 0 {
            text.push(sep);
        }
        match value {
            Value::Undefined | Value::Null => {}
            Value::Array(inner) => join_elements(heap, *inner, ",", open, text),
            Value::String(piece) => text.push(piece),
            Value::BigInt(digits) => text.push(&digits.to_string()),
            other => text.push(&other.to_string()),
        }
    }
    open.pop();
}

pub fn to_string(args: &[Value], heap: &mut Heap) -> Value {
    join(args, heap)
}

pub fn splice(args: &[Value], heap: &mut Heap) -> Value {
    let receiver = match args.first() {
        Some(Value::Array(id)) => *id,
        _ => return Value::Undefined,
    };
    let elements = heap.array_elements(receiver).map(|e| e.to_vec());
    let elements: Vec<Value> = elements.unwrap_or_default();
    let len = elements.len() as i32;
    let start = args
        .get(1)
        .map(super::to_number)
        .map(|n| {
            if n.is_nan() {
                0
            } else if n < 0.0 {
                (len as f64 + n).max(0.0) as i32
            } else {
                n.min(len as f64) as i32
            }
        })
        .unwrap_or(0)
        .max(0) as usize;
    let delete_count = args
        .get(2)
        .map(super::to_number)
        .map(|n| {
            if n.is_nan() || n < 0.0 {
                0
            } else {
                n.min((len - start as i32).max(0) as f64) as i32
            }
        })
        .unwrap_or((len - start as i32).max(0))
        .max(0) as usize;
    let _add_count = args.len().saturating_sub(3);
    let removed_id = heap.alloc_array();
    for i in start..(start + delete_count).min(elements.len()) {
        if let Some(v) = elements.get(i) {
            heap.array_push(removed_id, v.clone());
        }
    }
    let mut new_elements: Vec<Value> = elements[..start].to_vec();
    for v in args.iter().skip(3) {
        new_elements.push(v.clone());
    }
    if start + delete_count < elements.len() {
        new_elements.extend(elements[start + delete_count..].iter().cloned());
    }
    heap.array_splice(receiver, new_elements);
    Value::Array(removed_id)
}

/// Default sort: values by their string form, then `undefined`s, then holes.
pub fn sort(args: &[Value], heap: &mut Heap) -> Value {
    let receiver = match args.first() {
        Some(Value::Array(id)) => *id,
        _ => return Value::Undefined,
    };
    let elements: Vec<Value> = heap.array_elements(receiver).map(|e| e.to_vec()).unwrap_or_default();
    let present: Vec<Value> = (0..elements.len())
        .filter(|&index| !heap.array_is_hole(receiver, index))
        .map(|index| elements[index].clone())
        .collect();
    let present_count = present.len();
    let (undefined, mut defined): (Vec<Value>, Vec<Value>) = present.into_iter().partition(|v| matches!(v, Value::Undefined));
    defined.sort_by_key(|a| a.to_string());
    let undefined_count = undefined.len();
    defined.extend(undefined);
    defined.resize(elements.len(), Value::Undefined);
    heap.array_splice(receiver, defined);
    // The holes move behind the sorted elements, keeping the length.
    heap.array_mark_holes_from(receiver, present_count);
    Value::Array(receiver)
}

pub fn to_locale_string(args: &[Value], heap: &mut Heap) -> Value {
    to_string(args, heap)
}

pub fn flat(args: &[Value], heap: &mut Heap) -> Value {
    let receiver = match args.first() {
        Some(Value::Array(id)) => *id,
        _ => return Value::Undefined,
    };
    let depth = args.get(1).map(super::to_number).unwrap_or(1.0) as i32;
    let bounded = depth <= DEEPEST as i32;
    let depth = depth.clamp(1, DEEPEST as i32);
    let mut out: Vec<Value> = Vec::new();
    let mut stack: Vec<(Value, i32)> = Vec::new();
    let elements: Vec<Value> = heap
        .array_elements(receiver)
        .map(|e| e.to_vec())
        .unwrap_or_default();
    for v in elements.into_iter().rev() {
        stack.push((v, depth));
    }
    while let Some((v, d)) = stack.pop() {
        if let Value::Array(nested_id) = v {
            if d > 1 {
                let nested: Vec<Value> = heap
                    .array_elements(nested_id)
                    .map(|e| e.to_vec())
                    .unwrap_or_default();
                for v in nested.into_iter().rev() {
                    stack.push((v, d - 1));
                }
            } else if !bounded {
                refuse_depth();
                return Value::Undefined;
            } else if let Some(nested) = heap.array_elements(nested_id) {
                out.extend(nested.iter().cloned());
            }
        } else {
            out.push(v);
        }
    }
    let new_id = heap.alloc_array();
    for v in out {
        heap.array_push(new_id, v);
    }
    Value::Array(new_id)
}

pub fn copy_within(args: &[Value], heap: &mut Heap) -> Value {
    let receiver = match args.first() {
        Some(Value::Array(id)) => *id,
        _ => return Value::Undefined,
    };
    let elements = heap.array_elements(receiver).map(|e| e.to_vec());
    let mut elements: Vec<Value> = elements.unwrap_or_default();
    let len = elements.len() as i32;
    let target = args
        .get(1)
        .map(super::to_number)
        .map(|n| {
            if n.is_nan() {
                0
            } else {
                let i = n as i32;
                if i < 0 { (len + i).max(0) } else { i.min(len) }
            }
        })
        .unwrap_or(0) as usize;
    let start = args
        .get(2)
        .map(super::to_number)
        .map(|n| {
            if n.is_nan() {
                0
            } else {
                let i = n as i32;
                if i < 0 { (len + i).max(0) } else { i.min(len) }
            }
        })
        .unwrap_or(0) as usize;
    let end = args
        .get(3)
        .map(super::to_number)
        .map(|n| {
            if n.is_nan() {
                len
            } else {
                let i = n as i32;
                if i < 0 { (len + i).max(0) } else { i.min(len) }
            }
        })
        .unwrap_or(len) as usize;
    let len_usize = len.max(0) as usize;
    let count = end
        .saturating_sub(start)
        .min(len_usize.saturating_sub(target));
    let moved = elements.get(start..start + count).map(<[Value]>::to_vec).unwrap_or_default();
    for (slot, value) in elements.iter_mut().skip(target).zip(moved) {
        *slot = value;
    }
    heap.array_splice(receiver, elements);
    Value::Array(receiver)
}

pub fn array_from(args: &[Value], heap: &mut Heap) -> Value {
    let source = args.first();
    let arr_id = heap.alloc_array();
    if let Some(src) = source {
        match src {
            Value::Array(src_id) => {
                let elems: Vec<Value> = heap
                    .array_elements(*src_id)
                    .map(|e| e.to_vec())
                    .unwrap_or_default();
                for v in elems {
                    heap.array_push(arr_id, v);
                }
            }
            Value::String(s) => {
                for c in s.chars() {
                    heap.array_push(arr_id, Value::String(JsStr::from(c.to_string())));
                }
            }
            Value::Object(obj_id) => {
                let len_val = heap.get_prop(*obj_id, "length");
                let len = super::to_number(&len_val);
                if len.fract() == 0.0 && (0.0..=10_000_000.0).contains(&len) {
                    let n = len as usize;
                    for i in 0..n {
                        let key = i.to_string();
                        let v = heap.get_prop(*obj_id, &key);
                        heap.array_push(arr_id, v);
                    }
                }
            }
            _ => {}
        }
    }
    Value::Array(arr_id)
}

#[cfg(test)]
mod array_from_tests {
    use super::*;
    use crate::runtime::Heap;

    #[test]
    fn join_prints_a_bigint_without_its_suffix() {
        let mut heap = Heap::new();
        let array = heap.alloc_array();
        heap.array_push(array, Value::BigInt("2".into()));
        heap.array_push(array, Value::Int(3));
        assert_eq!(join(&[Value::Array(array)], &mut heap).to_string(), "2,3");
    }

    #[test]
    fn array_from_object_with_length() {
        let mut heap = Heap::new();
        let obj_id = heap.alloc_object();
        heap.set_prop(obj_id, "length", Value::Int(3));
        let args = [Value::Object(obj_id)];
        let result = array_from(&args, &mut heap);
        if let Value::Array(arr_id) = result {
            assert_eq!(heap.array_len(arr_id), 3);
        } else {
            panic!("expected Array");
        }
    }

    #[test]
    fn array_from_array() {
        let mut heap = Heap::new();
        let src_id = heap.alloc_array();
        heap.array_push(src_id, Value::Int(1));
        heap.array_push(src_id, Value::Int(2));
        let args = [Value::Array(src_id)];
        let result = array_from(&args, &mut heap);
        if let Value::Array(arr_id) = result {
            let elems = heap.array_elements(arr_id).unwrap();
            assert_eq!(elems.len(), 2);
            assert_eq!(elems[0], Value::Int(1));
            assert_eq!(elems[1], Value::Int(2));
        } else {
            panic!("expected Array");
        }
    }
}

pub fn array_of(args: &[Value], heap: &mut Heap) -> Value {
    let arr_id = heap.alloc_array();
    for v in args {
        heap.array_push(arr_id, v.clone());
    }
    Value::Array(arr_id)
}

/// `Array(...)`: `new Array(n)` makes n holes; a length that is not a valid
/// array length is a RangeError.
pub fn array_create_checked(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    if let [_, single @ (Value::Int(_) | Value::Number(_))] = args {
        let n = to_number(single);
        if !(n.fract() == 0.0 && (0.0..=4_294_967_295.0).contains(&n)) {
            return Err(super::BuiltinError::Throw(super::error::range_error(&[Value::String(JsStr::from("Invalid array length".to_string()))], ctx.heap)));
        }
    }
    Ok(array_create(args, ctx.heap))
}

pub fn array_create(args: &[Value], heap: &mut Heap) -> Value {
    let arr_id = heap.alloc_array();
    if args.len() <= 1 {
        return Value::Array(arr_id);
    }
    if args.len() == 2 {
        let n = to_number(&args[1]);
        if n.fract() == 0.0 && (0.0..=10_000_000.0).contains(&n) {
            // `new Array(n)` has n holes, not n undefined elements.
            heap.set_array_prop(arr_id, "length", Value::Int(n as i32));
            return Value::Array(arr_id);
        }
    }
    for v in args.iter().skip(1) {
        heap.array_push(arr_id, v.clone());
    }
    Value::Array(arr_id)
}
