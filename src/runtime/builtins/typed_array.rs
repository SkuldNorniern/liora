//! `ArrayBuffer`, the typed arrays and `DataView`. Bytes live in the heap
//! (`heap::buffers`); a typed array's elements are read and written through
//! its buffer, so views over one buffer share data. A detached or shrunk
//! buffer leaves its views out of bounds, which their methods check.
use super::iterator::{self, IteratorKind, Walk, Yields};
use crate::runtime::JsStr;

use std::rc::Rc;

use super::native_call::{self, Each, NativeStep};
use super::{BuiltinContext, BuiltinError, error, is_callable_value, is_truthy, name as builtin_name, to_number};
use crate::runtime::heap::buffers::{DataViewRecord, ElementKind, TypedView, int_or_number};
use crate::runtime::{Heap, Value};

/// `2^53 - 1`, the largest `ToIndex` result.
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

pub(super) fn range_error(heap: &mut Heap, message: &str) -> BuiltinError {
    BuiltinError::Throw(error::range_error(&[Value::String(JsStr::from(message.to_string()))], heap))
}

pub(super) fn type_error(heap: &mut Heap, message: &str) -> BuiltinError {
    BuiltinError::Throw(error::type_error(&[Value::String(JsStr::from(message.to_string()))], heap))
}

/// `ToIntegerOrInfinity`.
fn to_integer(value: &Value) -> f64 {
    let n = to_number(value);
    if n.is_nan() { 0.0 } else { n.trunc() }
}

/// `ToIndex`: an integer from 0 to 2^53 - 1; `undefined` is 0.
fn to_index(value: &Value, heap: &mut Heap, what: &str) -> Result<usize, BuiltinError> {
    if matches!(value, Value::Undefined) {
        return Ok(0);
    }
    if matches!(value, Value::Symbol(_)) {
        return Err(type_error(heap, "Cannot convert a Symbol value to a number"));
    }
    let n = to_integer(value);
    if !(0.0..=MAX_SAFE).contains(&n) {
        return Err(range_error(heap, &format!("Invalid {what}")));
    }
    Ok(n as usize)
}

/// A relative index (`start`, `end`), clamped to `0..=length`; `undefined` gives `default`.
fn relative(value: &Value, length: usize, default: usize) -> usize {
    if matches!(value, Value::Undefined) {
        return default;
    }
    let n = to_integer(value);
    if n < 0.0 { (length as f64 + n).max(0.0) as usize } else { n.min(length as f64) as usize }
}

/// A typed array receiver that passed `ValidateTypedArray`.
struct Target {
    id: usize,
    view: TypedView,
    length: usize,
}

/// `ValidateTypedArray`: the receiver is a typed array whose buffer is attached and in bounds.
fn validate(args: &[Value], heap: &mut Heap, method: &str) -> Result<Target, BuiltinError> {
    let id = match args.first() {
        Some(Value::Object(id)) => *id,
        _ => return Err(type_error(heap, &format!("%TypedArray%.prototype.{method} called on a non-typed-array"))),
    };
    let Some(view) = heap.typed_view(id) else {
        return Err(type_error(heap, &format!("%TypedArray%.prototype.{method} called on a non-typed-array")));
    };
    match heap.typed_length_checked(view) {
        Some(length) => Ok(Target { id, view, length }),
        None => Err(type_error(heap, &format!("%TypedArray%.prototype.{method}: the buffer is detached or out of bounds"))),
    }
}

/// The typed array a getter is called on, if it is one.
fn receiver_view(args: &[Value], heap: &Heap) -> Option<(usize, TypedView)> {
    match args.first() {
        Some(Value::Object(id)) => heap.typed_view(*id).map(|view| (*id, view)),
        _ => None,
    }
}

fn elements(heap: &Heap, view: TypedView, length: usize) -> Vec<Value> {
    (0..length).map(|i| heap.typed_get(view, i)).collect()
}

/// Largest typed array allocation, in bytes.
const MAX_BYTES: usize = 1 << 31;

/// A new typed array of `kind` and `length`, over a fresh buffer.
fn allocate(kind: ElementKind, length: usize, heap: &mut Heap) -> usize {
    let buffer = heap.alloc_array_buffer(vec![0; length * kind.size()]);
    heap.alloc_typed_view(TypedView { kind, buffer, offset: 0, length, tracking: false })
}

fn is_bigint(kind: ElementKind) -> bool {
    matches!(kind, ElementKind::BigInt64 | ElementKind::BigUint64)
}

/// `ToBigInt` for the values BigInt arrays take: BigInts, booleans and strings.
fn to_bigint(value: &Value, heap: &mut Heap) -> Result<Value, BuiltinError> {
    let text = match value {
        Value::BigInt(text) => return Ok(Value::BigInt(text.clone())),
        Value::Bool(b) => return Ok(Value::BigInt(if *b { "1" } else { "0" }.into())),
        Value::String(s) if s.trim().is_empty() => return Ok(Value::BigInt("0".to_string().into())),
        Value::String(s) => s.to_string().trim().to_string(),
        _ => return Err(type_error(heap, "Cannot convert value to a BigInt")),
    };
    match crate::runtime::bigint::BigInt::parse_radix(&text, 10) {
        Some(big) => Ok(Value::BigInt(big.to_decimal().into())),
        None => Err(BuiltinError::Throw(error::syntax_error(&[Value::String(JsStr::from(format!("Cannot convert {text} to a BigInt")))], heap))),
    }
}

/// The value an element of `kind` stores for `value`: a BigInt or a number.
fn coerce(kind: ElementKind, value: &Value, heap: &mut Heap) -> Result<Value, BuiltinError> {
    if is_bigint(kind) {
        to_bigint(value, heap)
    } else if matches!(value, Value::Symbol(_)) {
        Err(type_error(heap, "Cannot convert a Symbol value to a number"))
    } else {
        Ok(Value::Number(to_number(value)))
    }
}

/// Rounds to the nearest half-precision value and returns its bits.
fn f64_to_f16_bits(x: f64) -> u16 {
    let sign: u16 = if x.is_sign_negative() { 0x8000 } else { 0 };
    let a = x.abs();
    if a.is_nan() {
        return 0x7e00;
    }
    if a.is_infinite() || a >= 65520.0 {
        return sign | 0x7c00;
    }
    if a < 6.103_515_625e-5 {
        // Subnormal: units of 2^-24, rounded half to even.
        let units = a / 5.960_464_477_539_063e-8;
        let floor = units.floor();
        let rounded = if units - floor > 0.5 || (units - floor == 0.5 && floor % 2.0 != 0.0) { floor + 1.0 } else { floor };
        return sign | rounded as u16;
    }
    let mut exponent = a.log2().floor() as i32;
    while a < 2f64.powi(exponent) {
        exponent -= 1;
    }
    while a >= 2f64.powi(exponent + 1) {
        exponent += 1;
    }
    let fraction = (a / 2f64.powi(exponent) - 1.0) * 1024.0;
    let floor = fraction.floor();
    let mut mantissa = if fraction - floor > 0.5 || (fraction - floor == 0.5 && floor % 2.0 != 0.0) { floor + 1.0 } else { floor } as u32;
    let mut biased = exponent + 15;
    if mantissa == 1024 {
        mantissa = 0;
        biased += 1;
    }
    if biased >= 31 {
        return sign | 0x7c00;
    }
    sign | ((biased as u16) << 10) | mantissa as u16
}

/// The number a half-precision value of `bits` stands for.
fn f16_bits_to_f64(bits: u16) -> f64 {
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = i32::from((bits >> 10) & 0x1f);
    let fraction = f64::from(bits & 0x3ff);
    let magnitude = match exponent {
        0 => fraction * 2f64.powi(-24),
        31 if fraction == 0.0 => f64::INFINITY,
        31 => f64::NAN,
        _ => (1.0 + fraction / 1024.0) * 2f64.powi(exponent - 15),
    };
    sign * magnitude
}

/// `DataView.prototype.getFloat16` and `setFloat16`.
fn data_view_float16(args: &[Value], ctx: &mut BuiltinContext, write: bool) -> Result<Value, BuiltinError> {
    let heap = &mut *ctx.heap;
    let record = data_view_of(args, heap, if write { "setFloat16" } else { "getFloat16" })?;
    let index = to_index(args.get(1).unwrap_or(&Value::Undefined), heap, "DataView index")?;
    let value = match args.get(2) {
        Some(v) if write && matches!(v, Value::Symbol(_)) => return Err(type_error(heap, "Cannot convert a Symbol value to a number")),
        Some(v) if write => Some(to_number(v)),
        _ => None,
    };
    let little = args.get(if write { 3 } else { 2 }).is_some_and(is_truthy);
    let Some(view_length) = data_view_length(record, heap) else {
        return Err(type_error(heap, "DataView is out of bounds or its buffer is detached"));
    };
    if index.saturating_add(2) > view_length {
        return Err(range_error(heap, "Offset is outside the bounds of the DataView"));
    }
    let start = record.offset + index;
    if let Some(number) = value {
        let mut bytes = f64_to_f16_bits(number).to_le_bytes();
        if !little {
            bytes.reverse();
        }
        if let Some(target) = heap.array_buffer_bytes_mut(record.buffer).and_then(|b| b.get_mut(start..start + 2)) {
            target.copy_from_slice(&bytes);
        }
        return Ok(Value::Undefined);
    }
    let mut bytes = heap.array_buffer_bytes(record.buffer).and_then(|b| b.get(start..start + 2)).map(<[u8]>::to_vec).unwrap_or_default();
    if !little {
        bytes.reverse();
    }
    let bits = u16::from_le_bytes([bytes.first().copied().unwrap_or(0), bytes.get(1).copied().unwrap_or(0)]);
    Ok(Value::Number(f16_bits_to_f64(bits)))
}

pub fn get_float16(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    data_view_float16(args, ctx, false)
}

pub fn set_float16(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    data_view_float16(args, ctx, true)
}

/// A new typed array of `kind` holding `values`, which are already coerced.
fn from_values(kind: ElementKind, values: &[Value], heap: &mut Heap) -> usize {
    let id = allocate(kind, values.len(), heap);
    if let Some(view) = heap.typed_view(id) {
        for (i, value) in values.iter().enumerate() {
            heap.typed_set_value(view, i, value);
        }
    }
    id
}

/// The values of an array-like or iterable source, before they are coerced.
fn source_values(source: &Value, heap: &Heap) -> Vec<Value> {
    match source {
        Value::Array(id) => heap.array_elements(*id).map(|e| e.to_vec()).unwrap_or_default(),
        Value::Set(id) => heap.set_values(*id),
        Value::Object(id) => match heap.typed_view(*id) {
            Some(view) => elements(heap, view, heap.typed_length(view)),
            None => {
                let length = to_number(&heap.get_prop(*id, "length"));
                let length = if length.is_finite() && length > 0.0 { length.min(MAX_SAFE) as usize } else { 0 };
                (0..length).map(|i| heap.get_prop(*id, &i.to_string())).collect()
            }
        },
        _ => Vec::new(),
    }
}

/// The new array's element count for a source (its `length`, or its size).
fn source_length(source: &Value, heap: &Heap) -> usize {
    match source {
        Value::Array(id) => heap.array_len(*id),
        Value::Set(id) => heap.set_size(*id),
        Value::Object(id) => match heap.typed_view(*id) {
            Some(view) => heap.typed_length(view),
            None => {
                let length = to_number(&heap.get_prop(*id, "length"));
                if length.is_finite() && length > 0.0 { length.min(MAX_SAFE) as usize } else { 0 }
            }
        },
        _ => 0,
    }
}

/// `new XArray(...)` for one element kind.
fn construct(kind: ElementKind, args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let heap = &mut *ctx.heap;
    let first = args.first().cloned().unwrap_or(Value::Undefined);
    match &first {
        Value::Object(buffer) if heap.is_array_buffer(*buffer) => {
            view_over_buffer(kind, *buffer, args.get(1).unwrap_or(&Value::Undefined), args.get(2).unwrap_or(&Value::Undefined), heap)
        }
        Value::Object(source) if heap.typed_view(*source).is_some() => {
            let Some(src) = heap.typed_view(*source) else { unreachable!() };
            let Some(length) = heap.typed_length_checked(src) else {
                return Err(type_error(heap, "Cannot construct a typed array from a detached buffer"));
            };
            if is_bigint(src.kind) != is_bigint(kind) {
                return Err(type_error(heap, "Cannot mix BigInt and other types, use explicit conversions"));
            }
            let values = elements(heap, src, length);
            Ok(Value::Object(from_values(kind, &values, heap)))
        }
        Value::Object(_) | Value::Array(_) | Value::Set(_) => {
            if source_length(&first, heap).saturating_mul(kind.size()) > MAX_BYTES {
                return Err(range_error(heap, "Array buffer allocation failed"));
            }
            let mut values = Vec::new();
            for value in source_values(&first, heap) {
                values.push(coerce(kind, &value, heap)?);
            }
            Ok(Value::Object(from_values(kind, &values, heap)))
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

/// A typed array of `kind` over `buffer`, from `byteOffset` and an optional `length`.
fn view_over_buffer(kind: ElementKind, buffer: usize, offset_arg: &Value, length_arg: &Value, heap: &mut Heap) -> Result<Value, BuiltinError> {
    let size = kind.size();
    let offset = to_index(offset_arg, heap, "typed array offset")?;
    if offset % size != 0 {
        return Err(range_error(heap, &format!("start offset of {} should be a multiple of {size}", kind.name())));
    }
    let new_length = if matches!(length_arg, Value::Undefined) { None } else { Some(to_index(length_arg, heap, "typed array length")?) };
    let Some(data) = heap.array_buffer_data(buffer) else { return Err(type_error(heap, "not an ArrayBuffer")) };
    if data.detached {
        return Err(type_error(heap, "Cannot construct a typed array over a detached buffer"));
    }
    let (byte_length, resizable) = (data.bytes.len(), data.max_length.is_some());
    let view = match new_length {
        None if resizable => {
            if offset > byte_length {
                return Err(range_error(heap, &format!("Start offset {offset} is outside the bounds of the buffer")));
            }
            TypedView { kind, buffer, offset, length: 0, tracking: true }
        }
        None => {
            if byte_length % size != 0 {
                return Err(range_error(heap, &format!("byte length of {} should be a multiple of {size}", kind.name())));
            }
            if offset > byte_length {
                return Err(range_error(heap, &format!("Start offset {offset} is outside the bounds of the buffer")));
            }
            TypedView { kind, buffer, offset, length: (byte_length - offset) / size, tracking: false }
        }
        Some(length) => {
            if offset + length.saturating_mul(size) > byte_length {
                return Err(range_error(heap, &format!("Invalid typed array length: {length}")));
            }
            TypedView { kind, buffer, offset, length, tracking: false }
        }
    };
    Ok(Value::Object(heap.alloc_typed_view(view)))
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
pub fn bigint64_array(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    construct(ElementKind::BigInt64, args, ctx)
}
pub fn biguint64_array(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    construct(ElementKind::BigUint64, args, ctx)
}

/// `%TypedArray%` is not a constructor: calling it throws.
pub fn abstract_typed_array(_args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    Err(type_error(ctx.heap, "Abstract class TypedArray not directly constructable"))
}

/// The element kind of a typed array constructor, read from its call hook.
fn kind_of_constructor(this: Option<&Value>, heap: &Heap) -> Option<ElementKind> {
    let Some(Value::Object(id)) = this else { return None };
    let Value::Builtin(hook) = heap.get_prop(*id, "__call__") else { return None };
    let name = builtin_name(hook);
    ElementKind::ALL.iter().copied().find(|kind| kind.name() == name)
}

/// `%TypedArray%.from(source, mapFn, thisArg)`: `this` is the typed array constructor.
pub fn from(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let Some(kind) = kind_of_constructor(args.first(), ctx.heap) else {
        return Err(type_error(ctx.heap, "%TypedArray%.from called on a non-typed-array constructor"));
    };
    let source = args.get(1).cloned().unwrap_or(Value::Undefined);
    let mapper = args.get(2).cloned().unwrap_or(Value::Undefined);
    let this_arg = args.get(3).cloned().unwrap_or(Value::Undefined);
    if !matches!(mapper, Value::Undefined) && !is_callable_value(&mapper, ctx.heap) {
        return Err(type_error(ctx.heap, "%TypedArray%.from: mapper is not a function"));
    }
    let values = Rc::new(source_values(&source, ctx.heap));
    if matches!(mapper, Value::Undefined) {
        let mut coerced = Vec::with_capacity(values.len());
        for value in values.iter() {
            coerced.push(coerce(kind, value, ctx.heap)?);
        }
        return Ok(Value::Object(from_values(kind, &coerced, ctx.heap)));
    }
    let count = values.len();
    let shared = values.clone();
    let each = Each {
        callee: mapper,
        this_arg,
        count,
        held: {
            let values = values.clone();
            Some(Rc::new(move |out: &Vec<Value>, held: &mut Vec<Value>| {
                held.extend(values.iter().cloned());
                held.extend(out.iter().cloned());
            }))
        },
        args: Rc::new(move |_, _: &Vec<Value>, i| vec![shared[i].clone(), int_or_number(i)]),
        step: Rc::new(|_, out: &mut Vec<Value>, _, value| {
            out.push(value);
            true
        }),
        finish: Rc::new(move |heap, out| Value::Object(from_values(kind, &out, heap))),
    };
    native_call::run(each.start(Vec::new(), ctx.heap), ctx.heap)
}

/// `%TypedArray%.of(...items)`: `this` is the typed array constructor.
pub fn of(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let Some(kind) = kind_of_constructor(args.first(), ctx.heap) else {
        return Err(type_error(ctx.heap, "%TypedArray%.of called on a non-typed-array constructor"));
    };
    let mut values = Vec::with_capacity(args.len().saturating_sub(1));
    for value in args.iter().skip(1) {
        values.push(coerce(kind, value, ctx.heap)?);
    }
    Ok(Value::Object(from_values(kind, &values, ctx.heap)))
}

// ---- ArrayBuffer ----------------------------------------------------------

pub fn array_buffer(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let heap = &mut *ctx.heap;
    let length = to_index(args.first().unwrap_or(&Value::Undefined), heap, "array buffer length")?;
    let max = match args.get(1) {
        Some(Value::Object(options)) => match heap.get_prop(*options, "maxByteLength") {
            Value::Undefined => None,
            value => Some(to_index(&value, heap, "array buffer max length")?),
        },
        _ => None,
    };
    if length > MAX_BYTES || max.is_some_and(|m| m > MAX_BYTES) {
        return Err(range_error(heap, "Array buffer allocation failed"));
    }
    if max.is_some_and(|m| length > m) {
        return Err(range_error(heap, "Invalid array buffer max length"));
    }
    Ok(Value::Object(heap.alloc_array_buffer_with_max(vec![0; length], max)))
}

fn this_buffer(args: &[Value], heap: &mut Heap, method: &str) -> Result<usize, BuiltinError> {
    match args.first() {
        Some(Value::Object(id)) if heap.is_array_buffer(*id) => Ok(*id),
        _ => Err(type_error(heap, &format!("ArrayBuffer.prototype.{method} called on incompatible receiver"))),
    }
}

/// The buffer's id and its state (`max_length`, `detached`), without the bytes.
fn buffer_data(args: &[Value], heap: &mut Heap, method: &str) -> Result<(usize, BufferState), BuiltinError> {
    let id = this_buffer(args, heap, method)?;
    let state = heap.array_buffer_data(id).map(|d| BufferState { max_length: d.max_length, detached: d.detached }).unwrap_or_default();
    Ok((id, state))
}

#[derive(Default)]
struct BufferState {
    max_length: Option<usize>,
    detached: bool,
}

/// `ArrayBuffer.prototype.slice(start, end)`.
pub fn array_buffer_slice(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let id = this_buffer(args, ctx.heap, "slice")?;
    if ctx.heap.array_buffer_data(id).is_some_and(|d| d.detached) {
        return Err(type_error(ctx.heap, "ArrayBuffer.prototype.slice: the buffer is detached"));
    }
    let bytes = ctx.heap.array_buffer_bytes(id).map(<[u8]>::to_vec).unwrap_or_default();
    let start = relative(args.get(1).unwrap_or(&Value::Undefined), bytes.len(), 0);
    let end = relative(args.get(2).unwrap_or(&Value::Undefined), bytes.len(), bytes.len()).max(start);
    Ok(Value::Object(ctx.heap.alloc_array_buffer(bytes[start..end].to_vec())))
}

/// `ArrayBuffer.prototype.resize(newLength)` on a resizable buffer.
pub fn array_buffer_resize(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (id, data) = buffer_data(args, ctx.heap, "resize")?;
    let Some(max) = data.max_length else {
        return Err(type_error(ctx.heap, "ArrayBuffer.prototype.resize: the buffer is not resizable"));
    };
    let length = to_index(args.get(1).unwrap_or(&Value::Undefined), ctx.heap, "array buffer length")?;
    if data.detached {
        return Err(type_error(ctx.heap, "ArrayBuffer.prototype.resize: the buffer is detached"));
    }
    if length > max {
        return Err(range_error(ctx.heap, "ArrayBuffer.prototype.resize: length exceeds maxByteLength"));
    }
    ctx.heap.resize_array_buffer(id, length);
    Ok(Value::Undefined)
}

/// `transfer` and `transferToFixedLength`: a new buffer with the bytes, the old one detached.
fn transfer(args: &[Value], ctx: &mut BuiltinContext, method: &str, keep_resizable: bool) -> Result<Value, BuiltinError> {
    let (id, data) = buffer_data(args, ctx.heap, method)?;
    let length = match args.get(1) {
        None | Some(Value::Undefined) => ctx.heap.array_buffer_bytes(id).map_or(0, <[u8]>::len),
        Some(value) => to_index(value, ctx.heap, "array buffer length")?,
    };
    if data.detached {
        return Err(type_error(ctx.heap, &format!("ArrayBuffer.prototype.{method}: the buffer is detached")));
    }
    let max = if keep_resizable { data.max_length } else { None };
    if max.is_some_and(|m| length > m) {
        return Err(range_error(ctx.heap, "ArrayBuffer.prototype.transfer: length exceeds maxByteLength"));
    }
    let mut bytes = ctx.heap.array_buffer_bytes(id).map(<[u8]>::to_vec).unwrap_or_default();
    bytes.resize(length, 0);
    let new_id = ctx.heap.alloc_array_buffer_with_max(bytes, max);
    ctx.heap.detach_array_buffer(id);
    Ok(Value::Object(new_id))
}

pub fn array_buffer_transfer(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    transfer(args, ctx, "transfer", true)
}

pub fn array_buffer_transfer_fixed(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    transfer(args, ctx, "transferToFixedLength", false)
}

/// The `ArrayBuffer.prototype` accessors.
pub fn ab_byte_length(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let id = this_buffer(args, ctx.heap, "byteLength")?;
    Ok(int_or_number(ctx.heap.array_buffer_bytes(id).map_or(0, <[u8]>::len)))
}

pub fn ab_max_byte_length(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (id, data) = buffer_data(args, ctx.heap, "maxByteLength")?;
    if data.detached {
        return Ok(Value::Int(0));
    }
    Ok(int_or_number(data.max_length.unwrap_or_else(|| ctx.heap.array_buffer_bytes(id).map_or(0, <[u8]>::len))))
}

pub fn ab_resizable(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (_, data) = buffer_data(args, ctx.heap, "resizable")?;
    Ok(Value::Bool(data.max_length.is_some()))
}

pub fn ab_detached(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (_, data) = buffer_data(args, ctx.heap, "detached")?;
    Ok(Value::Bool(data.detached))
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
    let offset = to_index(args.get(1).unwrap_or(&Value::Undefined), heap, "DataView offset")?;
    let Some(data) = heap.array_buffer_data(buffer) else { return Err(type_error(heap, "not an ArrayBuffer")) };
    if data.detached {
        return Err(type_error(heap, "Cannot construct a DataView over a detached buffer"));
    }
    let (byte_length, resizable) = (data.bytes.len(), data.max_length.is_some());
    if offset > byte_length {
        return Err(range_error(heap, &format!("Start offset {offset} is outside the bounds of the buffer")));
    }
    let record = match args.get(2) {
        None | Some(Value::Undefined) if resizable => DataViewRecord { buffer, offset, length: 0, tracking: true },
        None | Some(Value::Undefined) => DataViewRecord { buffer, offset, length: byte_length - offset, tracking: false },
        Some(length) => {
            let length = to_index(length, heap, "DataView length")?;
            if offset + length > byte_length {
                return Err(range_error(heap, &format!("Invalid DataView length {length}")));
            }
            DataViewRecord { buffer, offset, length, tracking: false }
        }
    };
    let prototype = heap.data_view_prototype();
    Ok(Value::Object(heap.alloc_data_view(record, prototype)))
}

/// The byte length a DataView sees now, `None` when its buffer is out of bounds.
fn data_view_length(record: DataViewRecord, heap: &Heap) -> Option<usize> {
    let data = heap.array_buffer_data(record.buffer)?;
    if data.detached {
        return None;
    }
    let bytes = data.bytes.len();
    if record.tracking {
        (record.offset <= bytes).then(|| bytes - record.offset)
    } else {
        (record.offset + record.length <= bytes).then_some(record.length)
    }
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
    let index = to_index(args.get(1).unwrap_or(&Value::Undefined), heap, "DataView index")?;
    let value = if write { Some(coerce(kind, args.get(2).unwrap_or(&Value::Undefined), heap)?) } else { None };
    let little = args.get(if write { 3 } else { 2 }).is_some_and(is_truthy);
    let Some(view_length) = data_view_length(record, heap) else {
        return Err(type_error(heap, "DataView is out of bounds or its buffer is detached"));
    };
    let size = kind.size();
    if index.saturating_add(size) > view_length {
        return Err(range_error(heap, "Offset is outside the bounds of the DataView"));
    }
    let start = record.offset + index;
    if let Some(value) = value {
        let mut bytes = match &value {
            Value::BigInt(text) => crate::runtime::bigint::BigInt::parse_radix(text, 10).map(|b| b.to_u64_wrapping()).unwrap_or(0).to_le_bytes().to_vec(),
            other => kind.encode(to_number(other)),
        };
        if !little {
            bytes.reverse();
        }
        if let Some(target) = heap.array_buffer_bytes_mut(record.buffer).and_then(|b| b.get_mut(start..start + size)) {
            target.copy_from_slice(&bytes);
        }
        return Ok(Value::Undefined);
    }
    let mut bytes = heap.array_buffer_bytes(record.buffer).and_then(|b| b.get(start..start + size)).map(<[u8]>::to_vec).unwrap_or_default();
    if !little {
        bytes.reverse();
    }
    Ok(kind.read(&bytes))
}

/// The `DataView.prototype` accessors.
fn data_view_of(args: &[Value], heap: &mut Heap, method: &str) -> Result<DataViewRecord, BuiltinError> {
    match args.first() {
        Some(Value::Object(id)) => match heap.data_view(*id) {
            Some(record) => Ok(record),
            None => Err(type_error(heap, &format!("DataView.prototype.{method} called on incompatible receiver"))),
        },
        _ => Err(type_error(heap, &format!("DataView.prototype.{method} called on incompatible receiver"))),
    }
}

pub fn dv_buffer(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    Ok(Value::Object(data_view_of(args, ctx.heap, "buffer")?.buffer))
}

pub fn dv_byte_length(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let record = data_view_of(args, ctx.heap, "byteLength")?;
    match data_view_length(record, ctx.heap) {
        Some(length) => Ok(int_or_number(length)),
        None => Err(type_error(ctx.heap, "DataView is out of bounds or its buffer is detached")),
    }
}

pub fn dv_byte_offset(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let record = data_view_of(args, ctx.heap, "byteOffset")?;
    match data_view_length(record, ctx.heap) {
        Some(_) => Ok(int_or_number(record.offset)),
        None => Err(type_error(ctx.heap, "DataView is out of bounds or its buffer is detached")),
    }
}

macro_rules! data_view_methods {
    ($($get:ident, $set:ident => $kind:ident;)*) => {
        $(
            pub fn $get(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
                data_view_access(args, ctx, ElementKind::$kind, false)
            }
            pub fn $set(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
                data_view_access(args, ctx, ElementKind::$kind, true)
            }
        )*
    };
}

data_view_methods! {
    get_int8, set_int8 => Int8;
    get_uint8, set_uint8 => Uint8;
    get_int16, set_int16 => Int16;
    get_uint16, set_uint16 => Uint16;
    get_int32, set_int32 => Int32;
    get_uint32, set_uint32 => Uint32;
    get_float32, set_float32 => Float32;
    get_float64, set_float64 => Float64;
    get_big_int64, set_big_int64 => BigInt64;
    get_big_uint64, set_big_uint64 => BigUint64;
}

// ---- %TypedArray%.prototype ---------------------------------------------------

pub fn ta_buffer(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    match receiver_view(args, ctx.heap) {
        Some((_, view)) => Ok(Value::Object(view.buffer)),
        None => Err(type_error(ctx.heap, "get %TypedArray%.prototype.buffer called on a non-typed-array")),
    }
}

pub fn ta_byte_length(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    match receiver_view(args, ctx.heap) {
        Some((_, view)) => Ok(int_or_number(ctx.heap.typed_length(view) * view.kind.size())),
        None => Err(type_error(ctx.heap, "get %TypedArray%.prototype.byteLength called on a non-typed-array")),
    }
}

pub fn ta_byte_offset(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    match receiver_view(args, ctx.heap) {
        Some((_, view)) => Ok(int_or_number(if ctx.heap.typed_length_checked(view).is_some() { view.offset } else { 0 })),
        None => Err(type_error(ctx.heap, "get %TypedArray%.prototype.byteOffset called on a non-typed-array")),
    }
}

pub fn ta_length(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    match receiver_view(args, ctx.heap) {
        Some((_, view)) => Ok(int_or_number(ctx.heap.typed_length(view))),
        None => Err(type_error(ctx.heap, "get %TypedArray%.prototype.length called on a non-typed-array")),
    }
}

pub fn ta_to_string_tag(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    Ok(match receiver_view(args, ctx.heap) {
        Some((_, view)) => Value::String(JsStr::from(view.kind.name().to_string())),
        None => Value::Undefined,
    })
}

/// `subarray(begin, end)`: a new view over the same buffer.
pub fn subarray(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let Some((_, view)) = receiver_view(args, ctx.heap) else {
        return Err(type_error(ctx.heap, "%TypedArray%.prototype.subarray called on a non-typed-array"));
    };
    let Some(length) = ctx.heap.typed_length_checked(view) else {
        return Err(type_error(ctx.heap, "%TypedArray%.prototype.subarray: the buffer is detached"));
    };
    let begin = relative(args.get(1).unwrap_or(&Value::Undefined), length, 0);
    let end_arg = args.get(2).unwrap_or(&Value::Undefined);
    let size = view.kind.size();
    let sub = if view.tracking && matches!(end_arg, Value::Undefined) {
        TypedView { offset: view.offset + begin * size, length: 0, tracking: true, ..view }
    } else {
        let end = relative(end_arg, length, length).max(begin);
        TypedView { offset: view.offset + begin * size, length: end - begin, tracking: false, ..view }
    };
    Ok(Value::Object(ctx.heap.alloc_typed_view(sub)))
}

/// `slice(start, end)`: a copy into a new buffer.
pub fn slice(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let target = validate(args, ctx.heap, "slice")?;
    let start = relative(args.get(1).unwrap_or(&Value::Undefined), target.length, 0);
    let end = relative(args.get(2).unwrap_or(&Value::Undefined), target.length, target.length).max(start);
    let values: Vec<Value> = (start..end).map(|i| ctx.heap.typed_get(target.view, i)).collect();
    Ok(Value::Object(from_values(target.view.kind, &values, ctx.heap)))
}

/// `set(source, offset)`: copies values in, as if read before writing.
pub fn set(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let target = validate(args, ctx.heap, "set")?;
    let offset = to_integer(args.get(2).unwrap_or(&Value::Undefined));
    if offset < 0.0 {
        return Err(range_error(ctx.heap, "offset is out of bounds"));
    }
    let source = args.get(1).cloned().unwrap_or(Value::Undefined);
    let values: Vec<Value> = match &source {
        Value::Object(id) if ctx.heap.typed_view(*id).is_some() => {
            let Some(src) = ctx.heap.typed_view(*id) else { unreachable!() };
            let Some(length) = ctx.heap.typed_length_checked(src) else {
                return Err(type_error(ctx.heap, "%TypedArray%.prototype.set: the source buffer is detached"));
            };
            if is_bigint(src.kind) != is_bigint(target.view.kind) {
                return Err(type_error(ctx.heap, "Cannot mix BigInt and other types, use explicit conversions"));
            }
            if offset + length as f64 > target.length as f64 {
                return Err(range_error(ctx.heap, "offset is out of bounds"));
            }
            elements(ctx.heap, src, length)
        }
        _ => {
            let raw = source_values(&source, ctx.heap);
            if offset + raw.len() as f64 > target.length as f64 {
                return Err(range_error(ctx.heap, "offset is out of bounds"));
            }
            let mut coerced = Vec::with_capacity(raw.len());
            for value in &raw {
                coerced.push(coerce(target.view.kind, value, ctx.heap)?);
            }
            coerced
        }
    };
    let offset = offset as usize;
    for (i, value) in values.iter().enumerate() {
        ctx.heap.typed_set_value(target.view, offset + i, value);
    }
    Ok(Value::Undefined)
}

pub fn fill(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let target = validate(args, ctx.heap, "fill")?;
    let value = coerce(target.view.kind, args.get(1).unwrap_or(&Value::Undefined), ctx.heap)?;
    let start = relative(args.get(2).unwrap_or(&Value::Undefined), target.length, 0);
    let end = relative(args.get(3).unwrap_or(&Value::Undefined), target.length, target.length);
    for i in start..end {
        ctx.heap.typed_set_value(target.view, i, &value);
    }
    Ok(Value::Object(target.id))
}

/// Element equality for the search methods: numbers compare numerically, BigInts by value.
/// `zero` makes `NaN` equal to itself (`includes`).
fn element_equal(element: &Value, search: &Value, zero: bool) -> bool {
    match (element, search) {
        (Value::BigInt(a), Value::BigInt(b)) => a == b,
        (Value::BigInt(_), _) | (_, Value::BigInt(_)) => false,
        (a @ (Value::Int(_) | Value::Number(_)), b @ (Value::Int(_) | Value::Number(_))) => {
            let (x, y) = (to_number(a), to_number(b));
            x == y || zero && x.is_nan() && y.is_nan()
        }
        _ => false,
    }
}

fn search(args: &[Value], ctx: &mut BuiltinContext, method: &str, backwards: bool, includes: bool) -> Result<Value, BuiltinError> {
    let target = validate(args, ctx.heap, method)?;
    let len = target.length;
    if len == 0 {
        return Ok(if includes { Value::Bool(false) } else { Value::Int(-1) });
    }
    let needle = args.get(1).cloned().unwrap_or(Value::Undefined);
    let view = target.view;
    // `fromIndex` converts through script when it is an object; the element
    // reads after that see a detached buffer as `undefined`, as the spec says.
    let from_arg = if args.len() > 2 { Some(args[2].clone()) } else { None };
    let finish = move |n: f64, heap: &mut Heap| -> Value {
        let found = if backwards {
            let k = if n >= 0.0 { n.min(len as f64 - 1.0) } else { len as f64 + n };
            if k < 0.0 {
                None
            } else {
                (0..=k as usize).rev().find(|i| element_equal(&heap.typed_get(view, *i), &needle, false))
            }
        } else if n == f64::INFINITY {
            None
        } else {
            let k = if n >= 0.0 { n.min(len as f64) as usize } else { (len as f64 + n).max(0.0) as usize };
            (k..len).find(|i| element_equal(&heap.typed_get(view, *i), &needle, includes))
        };
        if includes { Value::Bool(found.is_some()) } else { found.map(int_or_number).unwrap_or(Value::Int(-1)) }
    };
    let default_index = if backwards { len as f64 - 1.0 } else { 0.0 };
    let step = match from_arg {
        None => NativeStep::Done(finish(default_index, ctx.heap)),
        Some(value) => native_call::to_primitive(value, native_call::Hint::Number, ctx.heap, Box::new(move |primitive, heap| {
            let n = to_integer(&primitive);
            NativeStep::Done(finish(n, heap))
        })),
    };
    native_call::run(step, ctx.heap)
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
    let target = validate(args, ctx.heap, "join")?;
    let separator = match args.get(1) {
        None | Some(Value::Undefined) => ",".to_string(),
        Some(v) => v.to_string(),
    };
    let mut text = crate::runtime::js_str::TextBuilder::default();
    for (index, value) in elements(ctx.heap, target.view, target.length).iter().enumerate() {
        if index > 0 {
            text.push(&separator);
        }
        text.push(&value.to_string());
    }
    Ok(Value::String(JsStr::from(text.finish())))
}

pub fn to_string(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    join(&args[..args.len().min(1)], ctx)
}

pub fn reverse(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let target = validate(args, ctx.heap, "reverse")?;
    let values = elements(ctx.heap, target.view, target.length);
    for (i, value) in values.iter().rev().enumerate() {
        ctx.heap.typed_set_value(target.view, i, value);
    }
    Ok(Value::Object(target.id))
}

pub fn at(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let target = validate(args, ctx.heap, "at")?;
    let n = to_integer(args.get(1).unwrap_or(&Value::Undefined));
    let index = if n < 0.0 { target.length as f64 + n } else { n };
    Ok(if index < 0.0 || index >= target.length as f64 { Value::Undefined } else { ctx.heap.typed_get(target.view, index as usize) })
}

pub fn copy_within(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let target = validate(args, ctx.heap, "copyWithin")?;
    let len = target.length;
    let to = relative(args.get(1).unwrap_or(&Value::Undefined), len, 0);
    let from = relative(args.get(2).unwrap_or(&Value::Undefined), len, 0);
    let end = relative(args.get(3).unwrap_or(&Value::Undefined), len, len);
    let count = end.saturating_sub(from).min(len - to);
    if count > 0 {
        let values: Vec<Value> = (from..from + count).map(|i| ctx.heap.typed_get(target.view, i)).collect();
        for (i, value) in values.iter().enumerate() {
            ctx.heap.typed_set_value(target.view, to + i, value);
        }
    }
    Ok(Value::Object(target.id))
}

fn iterate(args: &[Value], ctx: &mut BuiltinContext, method: &str, yields: Yields) -> Result<Value, BuiltinError> {
    let target = validate(args, ctx.heap, method)?;
    Ok(iterator::make(IteratorKind::Array, Walk::Indexed(Value::Object(target.id)), yields, ctx.heap))
}

pub fn values(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    iterate(args, ctx, "values", Yields::Values)
}
pub fn keys(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    iterate(args, ctx, "keys", Yields::Keys)
}
pub fn entries(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    iterate(args, ctx, "entries", Yields::Entries)
}

fn callback(args: &[Value], heap: &mut Heap, method: &str) -> Result<(Target, Value, Value), BuiltinError> {
    let target = validate(args, heap, method)?;
    let callee = args.get(1).cloned().unwrap_or(Value::Undefined);
    if !is_callable_value(&callee, heap) {
        return Err(type_error(heap, &format!("%TypedArray%.prototype.{method}: callback is not a function")));
    }
    Ok((target, callee, args.get(2).cloned().unwrap_or(Value::Undefined)))
}

/// `map`: a typed array of the same kind holding the callback's results.
pub fn map(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (target, callee, this_arg) = callback(args, ctx.heap, "map")?;
    let (id, view, kind) = (target.id, target.view, target.view.kind);
    let each = Each {
        callee,
        this_arg,
        count: target.length,
        held: Some(Rc::new(move |out: &Vec<Value>, held: &mut Vec<Value>| {
            held.push(Value::Object(id));
            held.extend(out.iter().cloned());
        })),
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
    let (target, callee, this_arg) = callback(args, ctx.heap, "filter")?;
    let (id, view, kind) = (target.id, target.view, target.view.kind);
    let each = Each {
        callee,
        this_arg,
        count: target.length,
        held: Some(Rc::new(move |out: &Vec<Value>, held: &mut Vec<Value>| {
            held.push(Value::Object(id));
            held.extend(out.iter().cloned());
        })),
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

/// Sorts the elements of `view` in place, by the default order or by `comparator`.
/// Without a comparator: numeric, `NaN` last, `-0` before `+0`; BigInts by value.
pub(super) fn sort_default(view: TypedView, length: usize, heap: &mut Heap) {
    let values = elements(heap, view, length);
    if is_bigint(view.kind) {
        let mut keyed: Vec<i128> = values.iter().map(|v| if let Value::BigInt(s) = v { s.parse::<i128>().unwrap_or(0) } else { 0 }).collect();
        keyed.sort_unstable();
        for (i, key) in keyed.into_iter().enumerate() {
            heap.typed_set_value(view, i, &Value::BigInt(key.to_string().into()));
        }
        return;
    }
    let mut numbers: Vec<f64> = values.iter().map(to_number).collect();
    numbers.sort_by(|a, b| match (a.is_nan(), b.is_nan()) {
        (true, true) => std::cmp::Ordering::Equal,
        (true, false) => std::cmp::Ordering::Greater,
        (false, true) => std::cmp::Ordering::Less,
        _ => a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal).then_with(|| (b.is_sign_negative() as u8).cmp(&(a.is_sign_negative() as u8)).reverse()),
    });
    for (i, n) in numbers.into_iter().enumerate() {
        heap.typed_set_number(view, i, n);
    }
}

/// Checks the comparator of `sort`/`toSorted`: undefined or callable.
fn check_comparator(comparator: &Value, heap: &mut Heap) -> Result<(), BuiltinError> {
    if matches!(comparator, Value::Undefined) || is_callable_value(comparator, heap) {
        Ok(())
    } else {
        Err(type_error(heap, "The comparison function must be either a function or undefined"))
    }
}

pub fn sort(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let comparator = args.get(1).cloned().unwrap_or(Value::Undefined);
    check_comparator(&comparator, ctx.heap)?;
    let target = validate(args, ctx.heap, "sort")?;
    if matches!(comparator, Value::Undefined) {
        sort_default(target.view, target.length, ctx.heap);
        return Ok(Value::Object(target.id));
    }
    super::array_callbacks::sort(args, ctx)
}

/// `toSorted(comparefn)`: a sorted copy.
pub fn to_sorted(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let comparator = args.get(1).cloned().unwrap_or(Value::Undefined);
    check_comparator(&comparator, ctx.heap)?;
    let target = validate(args, ctx.heap, "toSorted")?;
    let values = elements(ctx.heap, target.view, target.length);
    let copy = from_values(target.view.kind, &values, ctx.heap);
    if matches!(comparator, Value::Undefined) {
        if let Some(view) = ctx.heap.typed_view(copy) {
            sort_default(view, target.length, ctx.heap);
        }
        return Ok(Value::Object(copy));
    }
    super::array_callbacks::sort(&[Value::Object(copy), comparator], ctx)?;
    Ok(Value::Object(copy))
}

/// `toReversed()`: a reversed copy.
pub fn to_reversed(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let target = validate(args, ctx.heap, "toReversed")?;
    let mut values = elements(ctx.heap, target.view, target.length);
    values.reverse();
    Ok(Value::Object(from_values(target.view.kind, &values, ctx.heap)))
}

/// `with(index, value)`: a copy with one element replaced.
pub fn with(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let target = validate(args, ctx.heap, "with")?;
    let len = target.length as f64;
    let relative_index = to_integer(args.get(1).unwrap_or(&Value::Undefined));
    let actual = if relative_index >= 0.0 { relative_index } else { len + relative_index };
    let value = coerce(target.view.kind, args.get(2).unwrap_or(&Value::Undefined), ctx.heap)?;
    if actual < 0.0 || actual >= len {
        return Err(range_error(ctx.heap, "Invalid typed array index"));
    }
    let mut values = elements(ctx.heap, target.view, target.length);
    values[actual as usize] = value;
    Ok(Value::Object(from_values(target.view.kind, &values, ctx.heap)))
}

/// `toLocaleString()`: the elements' strings joined by commas.
pub fn to_locale_string(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    join(&args[..args.len().min(1)], ctx)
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

    #[test]
    fn detaching_leaves_views_out_of_bounds() {
        let mut heap = Heap::new();
        let Value::Object(buffer) = ctx_call(&mut heap, array_buffer, &[Value::Int(8)]) else { panic!() };
        let Value::Object(bytes) = ctx_call(&mut heap, uint8_array, &[Value::Object(buffer)]) else { panic!() };
        heap.detach_array_buffer(buffer);
        assert_eq!(ctx_call(&mut heap, ab_detached, &[Value::Object(buffer)]), Value::Bool(true));
        assert_eq!(heap.get_prop(bytes, "length"), Value::Int(0));
        assert_eq!(heap.get_prop(bytes, "0"), Value::Undefined);
    }

    #[test]
    fn resizable_buffers_track_length_views() {
        let mut heap = Heap::new();
        let options = heap.alloc_object();
        heap.set_prop(options, "maxByteLength", Value::Int(16));
        let buffer = ctx_call(&mut heap, array_buffer, &[Value::Int(4), Value::Object(options)]);
        let Value::Object(buffer) = buffer else { panic!() };
        let Value::Object(view) = ctx_call(&mut heap, uint8_array, &[Value::Object(buffer)]) else { panic!() };
        assert_eq!(heap.get_prop(view, "length"), Value::Int(4));
        ctx_call(&mut heap, array_buffer_resize, &[Value::Object(buffer), Value::Int(9)]);
        assert_eq!(heap.get_prop(view, "length"), Value::Int(9));
    }
}
