//! `ArrayBuffer`, the typed arrays and `DataView`. Bytes live in the heap
//! (`heap::buffers`); a typed array's elements are read and written through
//! its buffer, so views over one buffer share data.
use crate::runtime::JsStr;

use std::rc::Rc;

use super::native_call::{self, Each};
use super::{BuiltinContext, BuiltinError, error, is_callable_value, is_truthy, to_number};
use crate::runtime::heap::buffers::{DataViewRecord, ElementKind, TypedView, int_or_number};
use crate::runtime::{Heap, Value};

fn range_error(heap: &mut Heap, message: &str) -> BuiltinError {
    BuiltinError::Throw(error::range_error(&[Value::String(JsStr::from(message.to_string()))], heap))
}

fn type_error(heap: &mut Heap, message: &str) -> BuiltinError {
    BuiltinError::Throw(error::type_error(&[Value::String(JsStr::from(message.to_string()))], heap))
}

/// `ToIndex`: a non-negative integer no larger than 2^53 - 1.
fn to_index(value: Option<&Value>, heap: &mut Heap, what: &str) -> Result<usize, BuiltinError> {
    let n = match value {
        None | Some(Value::Undefined) => return Ok(0),
        Some(v) => to_number(v),
    };
    let n = if n.is_nan() { 0.0 } else { n.trunc() };
    if !(0.0..=9_007_199_254_740_991.0).contains(&n) {
        return Err(range_error(heap, &format!("Invalid {what}")));
    }
    Ok(n as usize)
}

/// Relative index arguments (`start`, `end`): negatives count from `length`.
fn relative(value: Option<&Value>, length: usize, default: usize) -> usize {
    match value {
        None | Some(Value::Undefined) => default,
        Some(v) => {
            let n = to_number(v);
            let n = if n.is_nan() { 0.0 } else { n.trunc() };
            if n < 0.0 { (length as f64 + n).max(0.0) as usize } else { n.min(length as f64) as usize }
        }
    }
}

/// The typed array a method was called on.
fn this_view(args: &[Value], heap: &mut Heap, method: &str) -> Result<(usize, TypedView), BuiltinError> {
    match args.first() {
        Some(Value::Object(id)) => match heap.typed_view(*id) {
            Some(view) => Ok((*id, view)),
            None => Err(type_error(heap, &format!("%TypedArray%.prototype.{method} called on a non-typed-array"))),
        },
        _ => Err(type_error(heap, &format!("%TypedArray%.prototype.{method} called on a non-typed-array"))),
    }
}

fn elements(heap: &Heap, view: TypedView) -> Vec<Value> {
    (0..view.length).map(|i| heap.typed_get(view, i)).collect()
}

/// A new typed array of `kind` and `length`, over a fresh buffer.
fn allocate(kind: ElementKind, length: usize, heap: &mut Heap) -> usize {
    let buffer = heap.alloc_array_buffer(vec![0; length * kind.size()]);
    heap.alloc_typed_view(TypedView { kind, buffer, offset: 0, length })
}

/// A new typed array of `kind` holding `values`.
fn from_values(kind: ElementKind, values: &[Value], heap: &mut Heap) -> usize {
    let id = allocate(kind, values.len(), heap);
    if let Some(view) = heap.typed_view(id) {
        for (i, value) in values.iter().enumerate() {
            heap.typed_set_value(view, i, value);
        }
    }
    id
}

/// Largest typed array allocation, in bytes.
const MAX_BYTES: usize = 1 << 31;

/// The length of an array-like or iterable source, before reading it.
fn source_length(source: &Value, heap: &Heap) -> usize {
    match source {
        Value::Array(id) => heap.array_len(*id),
        Value::Set(id) => heap.set_size(*id),
        Value::Object(id) => match heap.typed_view(*id) {
            Some(view) => view.length,
            None => {
                let length = to_number(&heap.get_prop(*id, "length"));
                if length.is_finite() && length > 0.0 { length.min(9_007_199_254_740_991.0) as usize } else { 0 }
            }
        },
        _ => 0,
    }
}

/// A new typed array of `kind` filled from `source`, element by element.
fn from_source(kind: ElementKind, source: &Value, heap: &mut Heap) -> usize {
    let length = source_length(source, heap);
    let id = allocate(kind, length, heap);
    let Some(view) = heap.typed_view(id) else { return id };
    match source {
        Value::Object(object) if heap.typed_view(*object).is_none() => {
            for i in 0..length {
                let value = heap.get_prop(*object, &i.to_string());
                heap.typed_set_value(view, i, &value);
            }
        }
        _ => {
            for (i, value) in source_values(source, heap).iter().enumerate() {
                heap.typed_set_value(view, i, value);
            }
        }
    }
    id
}

/// The values of an array-like or iterable source for a constructor.
fn source_values(source: &Value, heap: &Heap) -> Vec<Value> {
    match source {
        Value::Array(id) => heap.array_elements(*id).map(|e| e.to_vec()).unwrap_or_default(),
        Value::Set(id) => heap.set_values(*id),
        Value::Object(id) => match heap.typed_view(*id) {
            Some(view) => elements(heap, view),
            None => {
                let length = to_number(&heap.get_prop(*id, "length"));
                let length = if length.is_finite() && length > 0.0 { length as usize } else { 0 };
                (0..length).map(|i| heap.get_prop(*id, &i.to_string())).collect()
            }
        },
        _ => Vec::new(),
    }
}

/// `new XArray(...)` for one element kind.
fn construct(kind: ElementKind, args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let heap = &mut *ctx.heap;
    match args.first() {
        Some(Value::Object(buffer)) if heap.is_array_buffer(*buffer) => {
            let buffer = *buffer;
            let size = kind.size();
            let offset = to_index(args.get(1), heap, "typed array offset")?;
            if offset % size != 0 {
                return Err(range_error(heap, &format!("start offset of {} should be a multiple of {size}", kind.name())));
            }
            let byte_length = heap.array_buffer_bytes(buffer).map(<[u8]>::len).unwrap_or(0);
            let length = match args.get(2) {
                None | Some(Value::Undefined) => {
                    if byte_length % size != 0 {
                        return Err(range_error(heap, &format!("byte length of {} should be a multiple of {size}", kind.name())));
                    }
                    if offset > byte_length {
                        return Err(range_error(heap, &format!("Start offset {offset} is outside the bounds of the buffer")));
                    }
                    (byte_length - offset) / size
                }
                Some(length) => {
                    let length = to_index(Some(length), heap, "typed array length")?;
                    if offset + length * size > byte_length {
                        return Err(range_error(heap, &format!("Invalid typed array length: {length}")));
                    }
                    length
                }
            };
            Ok(Value::Object(heap.alloc_typed_view(TypedView { kind, buffer, offset, length })))
        }
        Some(source @ (Value::Object(_) | Value::Array(_) | Value::Set(_))) => {
            if source_length(source, heap).saturating_mul(kind.size()) > MAX_BYTES {
                return Err(range_error(heap, "Array buffer allocation failed"));
            }
            Ok(Value::Object(from_source(kind, source, heap)))
        }
        other => {
            let length = to_index(other, heap, "typed array length")?;
            if length.saturating_mul(kind.size()) > MAX_BYTES {
                return Err(range_error(heap, "Array buffer allocation failed"));
            }
            Ok(Value::Object(allocate(kind, length, heap)))
        }
    }
}

pub fn int8_array(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    construct(ElementKind::Int8, args, ctx)
}
pub fn uint8_array(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    construct(ElementKind::Uint8, args, ctx)
}
pub fn uint8_clamped_array(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    construct(ElementKind::Uint8Clamped, args, ctx)
}
pub fn int16_array(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    construct(ElementKind::Int16, args, ctx)
}
pub fn uint16_array(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    construct(ElementKind::Uint16, args, ctx)
}
pub fn int32_array(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    construct(ElementKind::Int32, args, ctx)
}
pub fn uint32_array(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    construct(ElementKind::Uint32, args, ctx)
}
pub fn float32_array(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    construct(ElementKind::Float32, args, ctx)
}
pub fn float64_array(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    construct(ElementKind::Float64, args, ctx)
}

// ---- ArrayBuffer ----------------------------------------------------------

pub fn array_buffer(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let length = to_index(args.first(), ctx.heap, "array buffer length")?;
    if length > MAX_BYTES {
        return Err(range_error(ctx.heap, "Array buffer allocation failed"));
    }
    Ok(Value::Object(ctx.heap.alloc_array_buffer(vec![0; length])))
}

fn this_buffer(args: &[Value], heap: &mut Heap, method: &str) -> Result<usize, BuiltinError> {
    match args.first() {
        Some(Value::Object(id)) if heap.is_array_buffer(*id) => Ok(*id),
        _ => Err(type_error(heap, &format!("ArrayBuffer.prototype.{method} called on incompatible receiver"))),
    }
}

/// `ArrayBuffer.prototype.slice(start, end)`.
pub fn array_buffer_slice(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let id = this_buffer(args, ctx.heap, "slice")?;
    let bytes = ctx.heap.array_buffer_bytes(id).map(<[u8]>::to_vec).unwrap_or_default();
    let start = relative(args.get(1), bytes.len(), 0);
    let end = relative(args.get(2), bytes.len(), bytes.len()).max(start);
    Ok(Value::Object(ctx.heap.alloc_array_buffer(bytes[start..end].to_vec())))
}

pub fn array_buffer_resize(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let id = this_buffer(args, ctx.heap, "resize")?;
    let length = to_index(args.get(1), ctx.heap, "array buffer length")?;
    ctx.heap.resize_array_buffer(id, length);
    Ok(Value::Undefined)
}

/// `ArrayBuffer.isView(value)`.
pub fn array_buffer_is_view(args: &[Value], heap: &mut Heap) -> Value {
    Value::Bool(matches!(args.first(), Some(Value::Object(id)) if heap.typed_view(*id).is_some() || heap.data_view(*id).is_some()))
}

// ---- DataView --------------------------------------------------------------

pub fn data_view(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let heap = &mut *ctx.heap;
    let buffer = match args.first() {
        Some(Value::Object(id)) if heap.is_array_buffer(*id) => *id,
        _ => return Err(type_error(heap, "First argument to DataView constructor must be an ArrayBuffer")),
    };
    let byte_length = heap.array_buffer_bytes(buffer).map(<[u8]>::len).unwrap_or(0);
    let offset = to_index(args.get(1), heap, "DataView offset")?;
    if offset > byte_length {
        return Err(range_error(heap, &format!("Start offset {offset} is outside the bounds of the buffer")));
    }
    let length = match args.get(2) {
        None | Some(Value::Undefined) => byte_length - offset,
        Some(length) => to_index(Some(length), heap, "DataView length")?,
    };
    if offset + length > byte_length {
        return Err(range_error(heap, &format!("Invalid DataView length {length}")));
    }
    let prototype = heap.data_view_prototype();
    Ok(Value::Object(heap.alloc_data_view(DataViewRecord { buffer, offset, length }, prototype)))
}

/// `DataView.prototype.get*` / `set*` for one element kind.
fn data_view_access(args: &[Value], ctx: &mut BuiltinContext, kind: ElementKind, write: bool) -> Result<Value, BuiltinError> {
    let heap = &mut *ctx.heap;
    let record = match args.first() {
        Some(Value::Object(id)) => heap.data_view(*id),
        _ => None,
    };
    let Some(record) = record else {
        return Err(type_error(heap, "DataView method called on incompatible receiver"));
    };
    let index = to_index(args.get(1), heap, "DataView index")?;
    let size = kind.size();
    if index + size > record.length {
        return Err(range_error(heap, "Offset is outside the bounds of the DataView"));
    }
    let start = record.offset + index;
    if write {
        let little = args.get(3).is_some_and(is_truthy);
        let mut bytes = match (kind, args.get(2)) {
            (ElementKind::BigInt64 | ElementKind::BigUint64, Some(Value::BigInt(text))) => {
                crate::runtime::bigint::BigInt::parse_radix(text, 10).map(|b| b.to_u64_wrapping()).unwrap_or(0).to_le_bytes().to_vec()
            }
            (ElementKind::BigInt64 | ElementKind::BigUint64, _) => vec![0; 8],
            (_, value) => kind.encode(to_number(value.unwrap_or(&Value::Undefined))),
        };
        if !little {
            bytes.reverse();
        }
        if let Some(target) = heap.array_buffer_bytes_mut(record.buffer).and_then(|b| b.get_mut(start..start + size)) {
            target.copy_from_slice(&bytes);
        }
        return Ok(Value::Undefined);
    }
    let little = args.get(2).is_some_and(is_truthy);
    let mut bytes = heap.array_buffer_bytes(record.buffer).and_then(|b| b.get(start..start + size)).map(<[u8]>::to_vec).unwrap_or_default();
    if !little {
        bytes.reverse();
    }
    Ok(kind.read(&bytes))
}

pub fn get_int8(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    data_view_access(args, ctx, ElementKind::Int8, false)
}

pub fn set_int8(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    data_view_access(args, ctx, ElementKind::Int8, true)
}

pub fn get_uint8(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    data_view_access(args, ctx, ElementKind::Uint8, false)
}

pub fn set_uint8(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    data_view_access(args, ctx, ElementKind::Uint8, true)
}

pub fn get_int16(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    data_view_access(args, ctx, ElementKind::Int16, false)
}

pub fn set_int16(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    data_view_access(args, ctx, ElementKind::Int16, true)
}

pub fn get_uint16(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    data_view_access(args, ctx, ElementKind::Uint16, false)
}

pub fn set_uint16(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    data_view_access(args, ctx, ElementKind::Uint16, true)
}

pub fn get_int32(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    data_view_access(args, ctx, ElementKind::Int32, false)
}

pub fn set_int32(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    data_view_access(args, ctx, ElementKind::Int32, true)
}

pub fn get_uint32(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    data_view_access(args, ctx, ElementKind::Uint32, false)
}

pub fn set_uint32(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    data_view_access(args, ctx, ElementKind::Uint32, true)
}

pub fn get_float32(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    data_view_access(args, ctx, ElementKind::Float32, false)
}

pub fn set_float32(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    data_view_access(args, ctx, ElementKind::Float32, true)
}

pub fn get_float64(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    data_view_access(args, ctx, ElementKind::Float64, false)
}

pub fn set_float64(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    data_view_access(args, ctx, ElementKind::Float64, true)
}

// ---- %TypedArray%.prototype ---------------------------------------------------

/// `subarray(begin, end)`: a new view over the same buffer.
pub fn subarray(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (_, view) = this_view(args, ctx.heap, "subarray")?;
    let begin = relative(args.get(1), view.length, 0);
    let end = relative(args.get(2), view.length, view.length).max(begin);
    let sub = TypedView { offset: view.offset + begin * view.kind.size(), length: end - begin, ..view };
    Ok(Value::Object(ctx.heap.alloc_typed_view(sub)))
}

/// `slice(start, end)`: a copy into a new buffer.
pub fn slice(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (_, view) = this_view(args, ctx.heap, "slice")?;
    let start = relative(args.get(1), view.length, 0);
    let end = relative(args.get(2), view.length, view.length).max(start);
    let values: Vec<Value> = (start..end).map(|i| ctx.heap.typed_get(view, i)).collect();
    Ok(Value::Object(from_values(view.kind, &values, ctx.heap)))
}

/// `set(source, offset)`: copies values in, as if read before writing.
pub fn set(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (_, view) = this_view(args, ctx.heap, "set")?;
    let offset = to_index(args.get(2), ctx.heap, "offset")?;
    let source = args.get(1).unwrap_or(&Value::Undefined);
    if offset.saturating_add(source_length(source, ctx.heap)) > view.length {
        return Err(range_error(ctx.heap, "offset is out of bounds"));
    }
    let values = source_values(source, ctx.heap);
    if offset + values.len() > view.length {
        return Err(range_error(ctx.heap, "offset is out of bounds"));
    }
    for (i, value) in values.iter().enumerate() {
        ctx.heap.typed_set_value(view, offset + i, value);
    }
    Ok(Value::Undefined)
}

pub fn fill(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (id, view) = this_view(args, ctx.heap, "fill")?;
    let value = args.get(1).cloned().unwrap_or(Value::Undefined);
    let start = relative(args.get(2), view.length, 0);
    let end = relative(args.get(3), view.length, view.length);
    for i in start..end {
        ctx.heap.typed_set_value(view, i, &value);
    }
    Ok(Value::Object(id))
}

fn same_value_zero(a: &Value, b: &Value) -> bool {
    let (x, y) = (to_number(a), to_number(b));
    x == y || x.is_nan() && y.is_nan()
}

fn search(args: &[Value], ctx: &mut BuiltinContext, method: &str, backwards: bool, includes: bool) -> Result<Value, BuiltinError> {
    let (_, view) = this_view(args, ctx.heap, method)?;
    let target = args.get(1).cloned().unwrap_or(Value::Undefined);
    if !matches!(target, Value::Int(_) | Value::Number(_)) {
        return Ok(if includes { Value::Bool(false) } else { Value::Int(-1) });
    }
    let values = elements(ctx.heap, view);
    let matches = |v: &Value| if includes { same_value_zero(v, &target) } else { to_number(v) == to_number(&target) };
    let found = if backwards {
        let from = match args.get(2) {
            None | Some(Value::Undefined) => values.len().checked_sub(1),
            Some(v) => {
                let n = to_number(v).trunc();
                let n = if n < 0.0 { values.len() as f64 + n } else { n.min(values.len() as f64 - 1.0) };
                (n >= 0.0).then_some(n as usize)
            }
        };
        from.and_then(|from| (0..=from).rev().find(|i| matches(&values[*i])))
    } else {
        let from = relative(args.get(2), values.len(), 0);
        (from..values.len()).find(|i| matches(&values[*i]))
    };
    Ok(if includes { Value::Bool(found.is_some()) } else { found.map(int_or_number).unwrap_or(Value::Int(-1)) })
}

pub fn index_of(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    search(args, ctx, "indexOf", false, false)
}
pub fn last_index_of(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    search(args, ctx, "lastIndexOf", true, false)
}
pub fn includes(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    search(args, ctx, "includes", false, true)
}

pub fn join(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (_, view) = this_view(args, ctx.heap, "join")?;
    let separator = match args.get(1) {
        None | Some(Value::Undefined) => ",".to_string(),
        Some(v) => v.to_string(),
    };
    let text: Vec<String> = elements(ctx.heap, view).iter().map(Value::to_string).collect();
    Ok(Value::String(JsStr::from(text.join(&separator))))
}

pub fn to_string(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    join(&args[..args.len().min(1)], ctx)
}

pub fn reverse(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (id, view) = this_view(args, ctx.heap, "reverse")?;
    let values = elements(ctx.heap, view);
    for (i, value) in values.iter().rev().enumerate() {
        ctx.heap.typed_set_value(view, i, value);
    }
    Ok(Value::Object(id))
}

pub fn at(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (_, view) = this_view(args, ctx.heap, "at")?;
    let n = to_number(args.get(1).unwrap_or(&Value::Undefined));
    let n = if n.is_nan() { 0.0 } else { n.trunc() };
    let index = if n < 0.0 { view.length as f64 + n } else { n };
    Ok(if index < 0.0 || index >= view.length as f64 { Value::Undefined } else { ctx.heap.typed_get(view, index as usize) })
}

pub fn copy_within(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (id, view) = this_view(args, ctx.heap, "copyWithin")?;
    let target = relative(args.get(1), view.length, 0);
    let start = relative(args.get(2), view.length, 0);
    let end = relative(args.get(3), view.length, view.length);
    let values: Vec<Value> = (start..end.max(start)).map(|i| ctx.heap.typed_get(view, i)).collect();
    for (i, value) in values.iter().enumerate() {
        ctx.heap.typed_set_value(view, target + i, value);
    }
    Ok(Value::Object(id))
}

/// `values()`, `keys()`, `entries()` and `[Symbol.iterator]()`: iterators
/// over a snapshot of the elements.
fn iterate(args: &[Value], ctx: &mut BuiltinContext, method: &str, shape: fn(usize, Value, &mut Heap) -> Value) -> Result<Value, BuiltinError> {
    let (_, view) = this_view(args, ctx.heap, method)?;
    let values: Vec<Value> = elements(ctx.heap, view).into_iter().enumerate().map(|(i, v)| shape(i, v, ctx.heap)).collect();
    let array = ctx.heap.alloc_array();
    ctx.heap.array_splice(array, values);
    Ok(super::array::values(&[Value::Array(array)], ctx.heap))
}

pub fn values(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    iterate(args, ctx, "values", |_, v, _| v)
}
pub fn keys(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    iterate(args, ctx, "keys", |i, _, _| int_or_number(i))
}
pub fn entries(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    iterate(args, ctx, "entries", |i, v, heap| {
        let pair = heap.alloc_array();
        heap.array_splice(pair, vec![int_or_number(i), v]);
        Value::Array(pair)
    })
}

fn callback(args: &[Value], heap: &mut Heap, method: &str) -> Result<(usize, TypedView, Value, Value), BuiltinError> {
    let (id, view) = this_view(args, heap, method)?;
    let callee = args.get(1).cloned().unwrap_or(Value::Undefined);
    if !is_callable_value(&callee, heap) {
        return Err(type_error(heap, &format!("%TypedArray%.prototype.{method}: callback is not a function")));
    }
    Ok((id, view, callee, args.get(2).cloned().unwrap_or(Value::Undefined)))
}

/// `map`: a typed array of the same kind holding the callback's results.
pub fn map(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (id, view, callee, this_arg) = callback(args, ctx.heap, "map")?;
    let kind = view.kind;
    let each = Each {
        callee,
        this_arg,
        count: view.length,
        args: Rc::new(move |heap, _: &Vec<Value>, i| vec![heap.typed_get(view, i), int_or_number(i), Value::Object(id)]),
        step: Rc::new(|_, out: &mut Vec<Value>, _, value| {
            out.push(value);
            true
        }),
        finish: Rc::new(move |heap, out| Value::Object(from_values(kind, &out, heap))),
    };
    native_call::run(each.start(Vec::new(), ctx.heap), ctx.heap)
}

/// `filter`: a typed array of the same kind with the kept elements.
pub fn filter(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (id, view, callee, this_arg) = callback(args, ctx.heap, "filter")?;
    let kind = view.kind;
    let each = Each {
        callee,
        this_arg,
        count: view.length,
        args: Rc::new(move |heap, _: &Vec<Value>, i| vec![heap.typed_get(view, i), int_or_number(i), Value::Object(id)]),
        step: Rc::new(move |heap, out: &mut Vec<Value>, i, value| {
            if is_truthy(&value) {
                out.push(heap.typed_get(view, i));
            }
            true
        }),
        finish: Rc::new(move |heap, out| Value::Object(from_values(kind, &out, heap))),
    };
    native_call::run(each.start(Vec::new(), ctx.heap), ctx.heap)
}

/// Sorting with no comparator orders numerically, `NaN` last.
pub fn sort(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (id, view) = this_view(args, ctx.heap, "sort")?;
    if matches!(args.get(1), None | Some(Value::Undefined)) {
        let mut numbers: Vec<f64> = elements(ctx.heap, view).iter().map(to_number).collect();
        numbers.sort_by(|a, b| match (a.is_nan(), b.is_nan()) {
            (true, true) => std::cmp::Ordering::Equal,
            (true, false) => std::cmp::Ordering::Greater,
            (false, true) => std::cmp::Ordering::Less,
            _ => a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal).then_with(|| (b.is_sign_negative() as u8).cmp(&(a.is_sign_negative() as u8)).reverse()),
        });
        for (i, n) in numbers.into_iter().enumerate() {
            ctx.heap.typed_set_number(view, i, n);
        }
        return Ok(Value::Object(id));
    }
    super::array_callbacks::sort(args, ctx)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx_call(heap: &mut Heap, f: fn(&[Value], &mut BuiltinContext) -> Result<Value, BuiltinError>, args: &[Value]) -> Value {
        let mut ctx = BuiltinContext { heap, program: None };
        f(args, &mut ctx).expect("builtin succeeds")
    }

    #[test]
    fn views_share_their_buffer_and_convert_values() {
        let mut heap = Heap::new();
        let Value::Object(buffer) = ctx_call(&mut heap, array_buffer, &[Value::Int(8)]) else { panic!() };
        let Value::Object(bytes) = ctx_call(&mut heap, uint8_array, &[Value::Object(buffer)]) else { panic!() };
        let Value::Object(words) = ctx_call(&mut heap, uint16_array, &[Value::Object(buffer), Value::Int(2), Value::Int(1)]) else { panic!() };
        heap.set_prop(bytes, "2", Value::Int(0x1234 + 0x100));
        heap.set_prop(bytes, "3", Value::Int(-1));
        assert_eq!(heap.get_prop(bytes, "2"), Value::Int(0x34));
        assert_eq!(heap.get_prop(bytes, "3"), Value::Int(255));
        assert_eq!(heap.get_prop(words, "0"), Value::Int(0xFF34));
        assert_eq!(heap.get_prop(words, "length"), Value::Int(1));
        assert_eq!(heap.get_prop(words, "1"), Value::Undefined);
        let Value::Object(clamped) = ctx_call(&mut heap, uint8_clamped_array, &[Value::Int(3)]) else { panic!() };
        heap.set_prop(clamped, "0", Value::Number(300.0));
        heap.set_prop(clamped, "1", Value::Number(2.5));
        heap.set_prop(clamped, "2", Value::Number(-4.0));
        assert_eq!((heap.get_prop(clamped, "0"), heap.get_prop(clamped, "1"), heap.get_prop(clamped, "2")), (Value::Int(255), Value::Int(2), Value::Int(0)));
    }

    #[test]
    fn data_views_read_both_byte_orders() {
        let mut heap = Heap::new();
        let buffer = ctx_call(&mut heap, array_buffer, &[Value::Int(4)]);
        let view = ctx_call(&mut heap, data_view, &[buffer]);
        ctx_call(&mut heap, set_uint16, &[view.clone(), Value::Int(0), Value::Int(0x0102)]);
        assert_eq!(ctx_call(&mut heap, get_uint8, &[view.clone(), Value::Int(0)]), Value::Int(1));
        assert_eq!(ctx_call(&mut heap, get_uint16, &[view.clone(), Value::Int(0), Value::Bool(true)]), Value::Int(0x0201));
        ctx_call(&mut heap, set_float32, &[view.clone(), Value::Int(0), Value::Number(1.5), Value::Bool(true)]);
        assert_eq!(ctx_call(&mut heap, get_float32, &[view, Value::Int(0), Value::Bool(true)]), Value::Number(1.5));
    }
}

pub fn bigint64_array(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    construct(ElementKind::BigInt64, args, ctx)
}

pub fn biguint64_array(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    construct(ElementKind::BigUint64, args, ctx)
}

pub fn get_big_int64(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    data_view_access(args, ctx, ElementKind::BigInt64, false)
}

pub fn set_big_int64(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    data_view_access(args, ctx, ElementKind::BigInt64, true)
}

pub fn get_big_uint64(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    data_view_access(args, ctx, ElementKind::BigUint64, false)
}

pub fn set_big_uint64(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    data_view_access(args, ctx, ElementKind::BigUint64, true)
}
