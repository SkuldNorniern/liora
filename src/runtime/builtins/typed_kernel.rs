//! The primitives `realm/typed_array.js` builds the typed array, `ArrayBuffer` and
//! `DataView` API on. The script coerces and checks every argument in the order the
//! specification gives; these only read and write bytes and element slots.
use super::typed_array::{range_error, sort_default, type_error};
use super::native_call::{self, Each};
use super::{BuiltinContext, BuiltinError, is_truthy, to_number};
use std::cell::RefCell;
use std::rc::Rc;
use crate::runtime::heap::buffers::{DataViewRecord, ElementKind, TypedView, int_or_number};
use crate::runtime::{Heap, Value};

type Result = std::result::Result<Value, BuiltinError>;

const MAX_BYTES: usize = 1 << 31;

fn count(args: &[Value], at: usize) -> usize {
    let n = args.get(at).map_or(f64::NAN, to_number);
    if n.is_nan() || n < 0.0 { 0 } else { n as usize }
}

fn id(args: &[Value], at: usize) -> Option<usize> {
    match args.get(at) {
        Some(Value::Object(id)) => Some(*id),
        _ => None,
    }
}

fn kind_at(args: &[Value], at: usize) -> ElementKind {
    ElementKind::ALL[count(args, at).min(ElementKind::ALL.len() - 1)]
}

fn prototype(args: &[Value], at: usize) -> Option<Option<usize>> {
    id(args, at).map(Some)
}

fn signed(n: Option<usize>) -> Value {
    n.map_or(Value::Int(-1), int_or_number)
}

/// The kind index of a typed array, or -1.
pub fn ta_kind(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    Ok(Value::Int(id(args, 0).and_then(|o| ctx.heap.typed_view(o)).map_or(-1, |view| view.kind.index() as i32)))
}

/// The length of a typed array, -1 when out of bounds or detached.
pub fn ta_length(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let view = id(args, 0).and_then(|o| ctx.heap.typed_view(o));
    Ok(signed(view.and_then(|view| ctx.heap.typed_length_checked(view))))
}

/// The `[[ByteOffset]]` of a typed array.
pub fn ta_offset(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    Ok(signed(id(args, 0).and_then(|o| ctx.heap.typed_view(o)).map(|view| view.offset)))
}

pub fn ta_buffer(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    Ok(id(args, 0).and_then(|o| ctx.heap.typed_view(o)).map_or(Value::Undefined, |view| Value::Object(view.buffer)))
}

pub fn ta_tracking(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    Ok(Value::Bool(id(args, 0).and_then(|o| ctx.heap.typed_view(o)).is_some_and(|view| view.tracking)))
}

/// `taNew(kind, buffer | undefined, byteOffset, length | -1, prototype)`: over a fresh zeroed
/// buffer when none is given; `-1` makes a length-tracking view.
pub fn ta_new(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let kind = kind_at(args, 0);
    let length = args.get(3).map(to_number).filter(|n| *n >= 0.0).map(|n| n as usize);
    let heap = &mut *ctx.heap;
    let view = match id(args, 1) {
        Some(buffer) if heap.is_array_buffer(buffer) => TypedView { kind, buffer, offset: count(args, 2), length: length.unwrap_or(0), tracking: length.is_none() },
        _ => {
            let length = length.unwrap_or(0);
            if length.saturating_mul(kind.size()) > MAX_BYTES {
                return Err(range_error(heap, "Array buffer allocation failed"));
            }
            let buffer = heap.alloc_array_buffer(vec![0; length * kind.size()]);
            TypedView { kind, buffer, offset: 0, length, tracking: false }
        }
    };
    let object = heap.alloc_typed_view(view);
    if let Some(prototype) = prototype(args, 4) {
        heap.set_prototype(object, prototype);
    }
    Ok(Value::Object(object))
}

fn element_count(heap: &Heap, args: &[Value], at: usize) -> Option<(TypedView, usize)> {
    let view = heap.typed_view(id(args, at)?)?;
    Some((view, heap.typed_length_checked(view)?))
}

/// `taCopy(source, sourceIndex, target, targetIndex, count, ascending)`: converting between kinds
/// of one content type. The source is copied first, unless `ascending` asks for one element after
/// the other.
pub fn ta_copy(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let heap = &mut *ctx.heap;
    let (Some((from, from_length)), Some((to, to_length))) = (element_count(heap, args, 0), element_count(heap, args, 2)) else {
        return Err(type_error(heap, "typed array is detached or out of bounds"));
    };
    let (source_at, target_at, n) = (count(args, 1), count(args, 3), count(args, 4));
    let n = n.min(from_length.saturating_sub(source_at)).min(to_length.saturating_sub(target_at));
    if matches!(args.get(5), Some(Value::Bool(true))) {
        for i in 0..n {
            let value = heap.typed_get(from, source_at + i);
            heap.typed_set_value(to, target_at + i, &value);
        }
        return Ok(Value::Undefined);
    }
    if from.kind == to.kind {
        let size = from.kind.size();
        let (start, at) = (from.offset + source_at * size, to.offset + target_at * size);
        let bytes = heap.array_buffer_bytes(from.buffer).and_then(|b| b.get(start..start + n * size)).map(<[u8]>::to_vec).unwrap_or_default();
        if let Some(target) = heap.array_buffer_bytes_mut(to.buffer)
            && let Some(slot) = target.get_mut(at..at + bytes.len())
        {
            slot.copy_from_slice(&bytes);
        }
        return Ok(Value::Undefined);
    }
    let values: Vec<Value> = (0..n).map(|i| heap.typed_get(from, source_at + i)).collect();
    for (i, value) in values.iter().enumerate() {
        heap.typed_set_value(to, target_at + i, value);
    }
    Ok(Value::Undefined)
}

/// `taSort(array, length)`: the default order.
pub fn ta_sort(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    if let Some((view, length)) = element_count(ctx.heap, args, 0) {
        sort_default(view, length.min(count(args, 1)), ctx.heap);
    }
    Ok(Value::Undefined)
}

fn is_big(kind: ElementKind) -> bool {
    matches!(kind, ElementKind::BigInt64 | ElementKind::BigUint64)
}

fn element_number(kind: ElementKind, b: &[u8]) -> f64 {
    match kind {
        ElementKind::Int8 => f64::from(b[0] as i8),
        ElementKind::Uint8 | ElementKind::Uint8Clamped => f64::from(b[0]),
        ElementKind::Int16 => f64::from(i16::from_le_bytes([b[0], b[1]])),
        ElementKind::Uint16 => f64::from(u16::from_le_bytes([b[0], b[1]])),
        ElementKind::Int32 => f64::from(i32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        ElementKind::Uint32 => f64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        ElementKind::Float32 => f64::from(f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        ElementKind::Float64 => f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
        ElementKind::BigInt64 | ElementKind::BigUint64 => f64::NAN,
    }
}

fn element_big(kind: ElementKind, b: &[u8]) -> i128 {
    let word = [b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]];
    if kind == ElementKind::BigInt64 { i128::from(i64::from_le_bytes(word)) } else { i128::from(u64::from_le_bytes(word)) }
}

/// `taSearch(array, value, from, end, mode)`: the index of the first element in `from..end`
/// strictly equal to `value` (mode 0), the first the same value as it, zero signs apart (mode 1),
/// or the last one at or below `from` (mode 2); -1 for none.
pub fn ta_search(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let heap = &*ctx.heap;
    let Some((view, length)) = element_count(heap, args, 0) else { return Ok(Value::Int(-1)) };
    let mode = count(args, 4);
    let (from, end) = (count(args, 2), count(args, 3).min(length));
    let kind = view.kind;
    let size = kind.size();
    let Some(bytes) = heap.array_buffer_bytes(view.buffer) else { return Ok(Value::Int(-1)) };
    let Some(bytes) = bytes.get(view.offset..view.offset + length * size) else { return Ok(Value::Int(-1)) };
    let matches: Box<dyn Fn(&[u8]) -> bool> = match args.get(1) {
        Some(Value::Int(_) | Value::Number(_)) if !is_big(kind) => {
            let target = to_number(&args[1]);
            if target.is_nan() {
                if mode != 1 {
                    return Ok(Value::Int(-1));
                }
                Box::new(move |b| element_number(kind, b).is_nan())
            } else {
                Box::new(move |b| element_number(kind, b) == target)
            }
        }
        Some(Value::BigInt(text)) if is_big(kind) => {
            let Ok(target) = text.parse::<i128>() else { return Ok(Value::Int(-1)) };
            Box::new(move |b| element_big(kind, b) == target)
        }
        _ => return Ok(Value::Int(-1)),
    };
    let found = if mode == 2 {
        (0..length.min(from.saturating_add(1))).rev().find(|i| matches(&bytes[i * size..(i + 1) * size]))
    } else {
        (from..end).find(|i| matches(&bytes[i * size..(i + 1) * size]))
    };
    Ok(found.map_or(Value::Int(-1), int_or_number))
}

/// `taFill(array, value, start, end)` with a value already converted to the element type.
pub fn ta_fill(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let heap = &mut *ctx.heap;
    let Some((view, length)) = element_count(heap, args, 0) else { return Ok(Value::Undefined) };
    let (start, end) = (count(args, 2), count(args, 3).min(length));
    if start >= end {
        return Ok(Value::Undefined);
    }
    heap.typed_set_value(view, start, args.get(1).unwrap_or(&Value::Undefined));
    let size = view.kind.size();
    if let Some(bytes) = heap.array_buffer_bytes_mut(view.buffer)
        && let Some(region) = bytes.get_mut(view.offset + start * size..view.offset + end * size)
    {
        let (first, rest) = region.split_at_mut(size);
        for chunk in rest.chunks_exact_mut(size) {
            chunk.copy_from_slice(first);
        }
    }
    Ok(Value::Undefined)
}

/// `taReverse(array)`.
pub fn ta_reverse(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let heap = &mut *ctx.heap;
    let Some((view, length)) = element_count(heap, args, 0) else { return Ok(Value::Undefined) };
    let size = view.kind.size();
    if let Some(bytes) = heap.array_buffer_bytes_mut(view.buffer)
        && let Some(region) = bytes.get_mut(view.offset..view.offset + length * size)
    {
        for lower in 0..length / 2 {
            let upper = length - 1 - lower;
            let (head, tail) = region.split_at_mut(upper * size);
            head[lower * size..(lower + 1) * size].swap_with_slice(&mut tail[..size]);
        }
    }
    Ok(Value::Undefined)
}

/// `taJoin(array, separator, length)`: the elements as text, those past the end of the array empty.
pub fn ta_join(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let heap = &*ctx.heap;
    let Some(view) = id(args, 0).and_then(|o| heap.typed_view(o)) else { return Ok(Value::Undefined) };
    let separator = match args.get(1) {
        Some(Value::String(s)) => s.to_string(),
        _ => String::from(","),
    };
    let length = count(args, 2);
    let current = heap.typed_length(view);
    let mut out = String::new();
    for i in 0..length {
        if i > 0 {
            out.push_str(&separator);
        }
        if i >= current {
            continue;
        }
        match heap.typed_get(view, i) {
            Value::Int(n) => out.push_str(&n.to_string()),
            Value::Number(n) => out.push_str(&crate::runtime::value::number_to_js_string(n)),
            Value::BigInt(text) => out.push_str(&text),
            _ => {}
        }
    }
    Ok(Value::String(crate::runtime::JsStr::from(out)))
}

/// `taFromList(array, list)`: stores the numbers of an array into `array` from index 0.
pub fn ta_from_list(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let heap = &mut *ctx.heap;
    let Some((view, length)) = element_count(heap, args, 0) else { return Ok(Value::Undefined) };
    let Some(Value::Array(list)) = args.get(1) else { return Ok(Value::Undefined) };
    let values: Vec<Value> = heap.array_elements(*list).map(<[Value]>::to_vec).unwrap_or_default();
    for (i, value) in values.iter().enumerate().take(length.min(count(args, 2))) {
        heap.typed_set_value(view, i, value);
    }
    Ok(Value::Undefined)
}

/// Whether converting `value` to an element of `kind` runs no script and cannot throw.
fn converts_quietly(kind: ElementKind, value: &Value) -> bool {
    if is_big(kind) {
        matches!(value, Value::BigInt(_) | Value::Bool(_))
    } else {
        matches!(value, Value::Int(_) | Value::Number(_) | Value::Bool(_) | Value::Undefined | Value::Null | Value::String(_))
    }
}

/// `taMap(array, callback, thisArg)`: calls `callback` for each element and gathers the results
/// into a new array of the same kind. A result whose conversion could run script ends the walk
/// and comes back as a list of the results so far, the last one unconverted.
pub fn ta_map(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let heap = &mut *ctx.heap;
    let Some((view, length)) = element_count(heap, args, 0) else {
        return Err(type_error(heap, "typed array is detached or out of bounds"));
    };
    let target = id(args, 0).unwrap_or(0);
    let kind = view.kind;
    let stopped = Rc::new(RefCell::new(false));
    let seen = stopped.clone();
    let done = stopped.clone();
    let each = Each {
        callee: args.get(1).cloned().unwrap_or(Value::Undefined),
        this_arg: args.get(2).cloned().unwrap_or(Value::Undefined),
        count: length,
        held: Some(Rc::new(move |out: &Vec<Value>, held: &mut Vec<Value>| {
            held.push(Value::Object(target));
            held.extend(out.iter().cloned());
        })),
        args: Rc::new(move |heap, _: &Vec<Value>, i| vec![heap.typed_get(view, i), int_or_number(i), Value::Object(target)]),
        step: Rc::new(move |_, out: &mut Vec<Value>, _, value| {
            let quiet = converts_quietly(kind, &value);
            out.push(value);
            if !quiet {
                *seen.borrow_mut() = true;
            }
            quiet
        }),
        finish: Rc::new(move |heap, out| {
            if *done.borrow() {
                return Value::Array(heap.alloc_array_of(out));
            }
            let buffer = heap.alloc_array_buffer(vec![0; out.len() * kind.size()]);
            let made = heap.alloc_typed_view(TypedView { kind, buffer, offset: 0, length: out.len(), tracking: false });
            if let Some(view) = heap.typed_view(made) {
                for (i, value) in out.iter().enumerate() {
                    heap.typed_set_value(view, i, value);
                }
            }
            Value::Object(made)
        }),
    };
    let proto = id(args, 3);
    let result = native_call::run(each.start(Vec::new(), heap), heap)?;
    if let (Value::Object(made), Some(proto)) = (&result, proto) {
        heap.set_prototype(*made, Some(proto));
    }
    Ok(result)
}

/// `taFilter(array, callback, thisArg)`: the elements the callback keeps, in a new array of the
/// same kind, or in a list when one is `undefined` and the kind takes BigInts.
pub fn ta_filter(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let heap = &mut *ctx.heap;
    let Some((view, length)) = element_count(heap, args, 0) else {
        return Err(type_error(heap, "typed array is detached or out of bounds"));
    };
    let target = id(args, 0).unwrap_or(0);
    let kind = view.kind;
    let current = Rc::new(RefCell::new(Value::Undefined));
    let (read, kept) = (current.clone(), current.clone());
    let each = Each {
        callee: args.get(1).cloned().unwrap_or(Value::Undefined),
        this_arg: args.get(2).cloned().unwrap_or(Value::Undefined),
        count: length,
        held: Some(Rc::new(move |out: &Vec<Value>, held: &mut Vec<Value>| {
            held.push(Value::Object(target));
            held.extend(out.iter().cloned());
            held.push(current.borrow().clone());
        })),
        args: Rc::new(move |heap, _: &Vec<Value>, i| {
            let value = heap.typed_get(view, i);
            *read.borrow_mut() = value.clone();
            vec![value, int_or_number(i), Value::Object(target)]
        }),
        step: Rc::new(move |_, out: &mut Vec<Value>, _, result| {
            if is_truthy(&result) {
                out.push(kept.borrow().clone());
            }
            true
        }),
        finish: Rc::new(move |heap, out| {
            if is_big(kind) && out.iter().any(|value| matches!(value, Value::Undefined)) {
                return Value::Array(heap.alloc_array_of(out));
            }
            let buffer = heap.alloc_array_buffer(vec![0; out.len() * kind.size()]);
            let made = heap.alloc_typed_view(TypedView { kind, buffer, offset: 0, length: out.len(), tracking: false });
            if let Some(view) = heap.typed_view(made) {
                for (i, value) in out.iter().enumerate() {
                    heap.typed_set_value(view, i, value);
                }
            }
            Value::Object(made)
        }),
    };
    native_call::run(each.start(Vec::new(), heap), heap)
}

/// `taSortBy(array, comparator)`: sorts in place by a callable comparator.
pub fn ta_sort_by(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    super::array_callbacks::sort(args, ctx)
}

/// The kind of a buffer: 0 for an `ArrayBuffer`, 1 for a shared one, -1 for no buffer.
pub fn buf_kind(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    Ok(Value::Int(id(args, 0).and_then(|o| ctx.heap.array_buffer_data(o)).map_or(-1, |data| i32::from(data.shared))))
}

/// `bufState(buffer)`: bit 0 detached, bit 1 resizable, bit 2 immutable.
pub fn buf_state(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let Some(data) = id(args, 0).and_then(|o| ctx.heap.array_buffer_data(o)) else { return Ok(Value::Int(-1)) };
    Ok(Value::Int(i32::from(data.detached) | i32::from(data.max_length.is_some()) << 1 | i32::from(data.immutable) << 2))
}

pub fn buf_length(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    Ok(int_or_number(id(args, 0).and_then(|o| ctx.heap.array_buffer_bytes(o)).map_or(0, <[u8]>::len)))
}

/// The `maxByteLength`, -1 for a fixed-length buffer.
pub fn buf_max(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    Ok(signed(id(args, 0).and_then(|o| ctx.heap.array_buffer_data(o)).and_then(|data| data.max_length)))
}

/// `bufNew(shared, length, max | -1, prototype)`.
pub fn buf_new(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let heap = &mut *ctx.heap;
    let (length, max) = (count(args, 1), args.get(2).map(to_number).filter(|n| *n >= 0.0).map(|n| n as usize));
    if length > MAX_BYTES || max.is_some_and(|m| m > MAX_BYTES) {
        return Err(range_error(heap, "Array buffer allocation failed"));
    }
    let shared = args.first().is_some_and(|value| matches!(value, Value::Bool(true)));
    let prototype = prototype(args, 3).unwrap_or(None);
    Ok(Value::Object(heap.alloc_buffer(vec![0; length], max, shared, prototype)))
}

pub fn buf_resize(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    if let Some(buffer) = id(args, 0) {
        ctx.heap.resize_array_buffer(buffer, count(args, 1));
    }
    Ok(Value::Undefined)
}

/// `bufCopy(source, sourceStart, target, targetStart, count)`: bytes, as with `memmove`.
pub fn buf_copy(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let heap = &mut *ctx.heap;
    let (Some(from), Some(to)) = (id(args, 0), id(args, 2)) else { return Ok(Value::Undefined) };
    let (start, at, n) = (count(args, 1), count(args, 3), count(args, 4));
    let bytes: Vec<u8> = heap.array_buffer_bytes(from).map(|b| b.get(start..).unwrap_or(&[])[..n.min(b.len().saturating_sub(start))].to_vec()).unwrap_or_default();
    if let Some(target) = heap.array_buffer_bytes_mut(to)
        && at <= target.len()
    {
        let room = (target.len() - at).min(bytes.len());
        target[at..at + room].copy_from_slice(&bytes[..room]);
    }
    Ok(Value::Undefined)
}

/// `bufTransfer(buffer, length, keepResizable, immutable, prototype)`: a new buffer with the bytes;
/// the old one is detached.
pub fn buf_transfer(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let heap = &mut *ctx.heap;
    let Some(buffer) = id(args, 0) else { return Ok(Value::Undefined) };
    let max = if matches!(args.get(2), Some(Value::Bool(true))) { heap.array_buffer_data(buffer).and_then(|data| data.max_length) } else { None };
    let mut bytes = heap.array_buffer_bytes(buffer).map(<[u8]>::to_vec).unwrap_or_default();
    let length = count(args, 1);
    if length > MAX_BYTES {
        return Err(range_error(heap, "Array buffer allocation failed"));
    }
    bytes.resize(length, 0);
    let made = heap.alloc_buffer(bytes, max, false, heap_buffer_prototype(heap));
    if matches!(args.get(3), Some(Value::Bool(true))) {
        heap.set_buffer_immutable(made);
    }
    heap.detach_array_buffer(buffer);
    Ok(Value::Object(made))
}

/// `bufFreeze(buffer)`: the buffer's bytes can no longer be written.
pub fn buf_freeze(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    if let Some(buffer) = id(args, 0) {
        ctx.heap.set_buffer_immutable(buffer);
    }
    Ok(Value::Undefined)
}

fn heap_buffer_prototype(heap: &Heap) -> Option<usize> {
    heap.intrinsic("ArrayBuffer").as_object_id().and_then(|constructor| heap.get_prop(constructor, "prototype").as_object_id())
}

/// `dvNew(buffer, byteOffset, byteLength | -1, prototype)`.
pub fn dv_new(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let heap = &mut *ctx.heap;
    let Some(buffer) = id(args, 0) else { return Ok(Value::Undefined) };
    let length = args.get(2).map(to_number).filter(|n| *n >= 0.0).map(|n| n as usize);
    let record = DataViewRecord { buffer, offset: count(args, 1), length: length.unwrap_or(0), tracking: length.is_none() };
    Ok(Value::Object(heap.alloc_data_view(record, prototype(args, 3).unwrap_or(None))))
}

/// `dvInfo(view)`: its byte length, -1 when out of bounds, -2 for no `DataView`.
pub fn dv_length(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let heap = &*ctx.heap;
    let Some(record) = id(args, 0).and_then(|o| heap.data_view(o)) else { return Ok(Value::Int(-2)) };
    let Some(data) = heap.array_buffer_data(record.buffer) else { return Ok(Value::Int(-1)) };
    if data.detached {
        return Ok(Value::Int(-1));
    }
    let size = data.bytes.len();
    Ok(if record.tracking {
        if record.offset <= size { int_or_number(size - record.offset) } else { Value::Int(-1) }
    } else if record.offset + record.length <= size {
        int_or_number(record.length)
    } else {
        Value::Int(-1)
    })
}

pub fn dv_offset(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    Ok(signed(id(args, 0).and_then(|o| ctx.heap.data_view(o)).map(|record| record.offset)))
}

pub fn dv_buffer(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    Ok(id(args, 0).and_then(|o| ctx.heap.data_view(o)).map_or(Value::Undefined, |record| Value::Object(record.buffer)))
}

#[cfg(test)]
mod tests {
    use crate::realm::printed_by;

    fn run(body: &str) -> Vec<String> {
        printed_by(body)
    }

    #[test]
    fn elements_follow_canonical_numeric_keys() {
        let out = run(r#"
            var ta = new Int8Array(2); ta[0] = 3;
            print(Reflect.ownKeys(ta).join(), Reflect.set(ta, "-0", 1), "-0" in ta, delete ta[5], delete ta[0]);
            print(JSON.stringify(Object.getOwnPropertyDescriptor(ta, "0")));
            print(Reflect.defineProperty(ta, "0", { value: 7 }), ta[0], Reflect.defineProperty(ta, "0", { value: 1, configurable: false }), Reflect.defineProperty(ta, "5", { value: 1 }));
        "#);
        assert_eq!(out[0], "0,1 true false true false");
        assert_eq!(out[1], r#"{"value":3,"writable":true,"enumerable":true,"configurable":true}"#);
        assert_eq!(out[2], "true 7 false false");
    }

    #[test]
    fn an_index_never_reaches_the_prototype_chain() {
        let out = run(r#"
            Object.defineProperty(Int8Array.prototype, "0", { get() { throw new Error("get"); }, set(v) { throw new Error("set"); }, configurable: true });
            var ta = new Int8Array(2); ta[0] = 4;
            print(ta[0], ta[5], ta["1.5"], Reflect.set(ta, "5", 1));
        "#);
        assert_eq!(out, ["4 undefined undefined true"]);
    }

    #[test]
    fn species_and_immutable_buffers() {
        let out = run(r#"
            var ta = new Uint8Array([1, 2, 3]);
            print(ta.map(function (x) { return x * 2; }).join(), ta.subarray(1).join(), ta.slice(1, 2).join());
            var frozen = new ArrayBuffer(4).transferToImmutable();
            print(frozen.immutable, frozen.byteLength);
            try { new Uint8Array(frozen).fill(1); print("no"); } catch (e) { print(e.constructor.name); }
        "#);
        assert_eq!(out, ["2,4,6 2,3 2", "true 4", "TypeError"]);
    }

    #[test]
    fn a_resizable_buffer_moves_a_tracking_view() {
        let out = run(r#"
            var b = new ArrayBuffer(4, { maxByteLength: 8 });
            var ta = new Uint8Array(b); b.resize(8);
            print(ta.length, b.resizable, b.maxByteLength);
            b.resize(2); print(ta.length);
        "#);
        assert_eq!(out, ["8 true 8", "2"]);
    }

    #[test]
    fn base64_and_hex_round_trip() {
        let out = run(r#"
            var ta = new Uint8Array([72, 101, 108, 108, 111]);
            print(ta.toBase64(), ta.toHex(), Uint8Array.fromBase64("SGVsbG8=").join(), Uint8Array.fromHex("48656c6c6f").join());
            var into = new Uint8Array(3);
            var r = into.setFromBase64("SGVsbG8=");
            print(r.read, r.written, into.join());
        "#);
        assert_eq!(out, ["SGVsbG8= 48656c6c6f 72,101,108,108,111 72,101,108,108,111", "4 3 72,101,108"]);
    }

    #[test]
    fn atomics_work_on_one_thread() {
        let out = run(r#"
            var ia = new Int32Array(new SharedArrayBuffer(8));
            print(Atomics.add(ia, 0, 5), Atomics.load(ia, 0), Atomics.compareExchange(ia, 0, 5, 9), ia[0], Atomics.wait(ia, 0, 1, 0), Atomics.notify(ia, 0));
        "#);
        assert_eq!(out, ["0 5 5 9 not-equal 0"]);
    }

    #[test]
    fn element_loops_run_in_one_native_call() {
        let out = run(r#"
            var f = new Float64Array([3, 1, 2, NaN, -0, 0]);
            print(f.indexOf(2), f.includes(NaN), f.indexOf(NaN), f.lastIndexOf(0), new Uint8Array(4).fill(7, 1, 3).join());
            print(new Int8Array([1, 2, 3]).reverse().join(), new Float64Array([3, 1, 2, -0, 0]).sort().join(), Object.is(new Float64Array([0, -0]).sort()[0], -0));
            print(new BigInt64Array([3n, 1n]).toSorted().join(), new Uint8Array([1, 2, 3]).toReversed().join(), new Uint8Array([1, 2]).with(1, 9).join());
        "#);
        assert_eq!(out, ["2 true -1 5 0,7,7,0", "3,2,1 0,0,1,2,3 true", "1,3 3,2,1 1,9"]);
    }

    #[test]
    fn callbacks_see_species_and_conversions_in_order() {
        let out = run(r#"
            var log = [];
            var ta = new Uint8Array([1, 2, 3]);
            var mapped = ta.map(function (x) { return { valueOf() { log.push("v" + x); return x * 2; } }; });
            print(mapped.join(), log.join());
            print(ta.filter(function (x) { return x > 1; }).join(), ta.sort(function (a, b) { return { valueOf() { return b - a; } }; }).join());
            class Sub extends Uint8Array {}
            print(new Sub(4).subarray(1, 3).constructor === Sub, new Sub(2).map(function (x) { return x; }) instanceof Sub, ta.subarray(1).length);
        "#);
        assert_eq!(out, ["2,4,6 v1,v2,v3", "2,3 3,2,1", "true true 2"]);
    }

    #[test]
    fn data_view_coerces_objects_in_order() {
        let out = run(r#"
            var dv = new DataView(new ArrayBuffer(8));
            dv.setInt16({ valueOf() { return 2; } }, { valueOf() { return 258; } }, true);
            print(dv.getUint8(2), dv.getUint8(3), dv.getInt16("2", 1));
            try { dv.getInt8(8); } catch (e) { print(e.constructor.name); }
            try { DataView.prototype.getInt8.call({}, 0); } catch (e) { print(e.constructor.name); }
        "#);
        assert_eq!(out, ["2 1 258", "RangeError", "TypeError"]);
    }
}
