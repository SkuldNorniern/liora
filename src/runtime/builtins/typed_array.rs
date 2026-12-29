//! `ArrayBuffer`, the typed arrays and `DataView`. Bytes live in the heap
//! (`heap::buffers`); a typed array's elements are read and written through
//! its buffer, so views over one buffer share data. A detached or shrunk
//! buffer leaves its views out of bounds, which their methods check.
use super::iterator::{self, IteratorKind, Walk, Yields};
use crate::runtime::JsStr;

use super::native_call::{self, NativeStep};
use super::{BuiltinContext, BuiltinError, error, is_truthy, to_number};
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
    } else if matches!(value, Value::Symbol(_) | Value::BigInt(_)) {
        Err(type_error(heap, "Cannot convert a Symbol or BigInt value to a number"))
    } else {
        Ok(Value::Number(to_number(value)))
    }
}

fn store_converted(heap: &mut Heap, id: usize, key: &str, value: &Value) -> Result<(), BuiltinError> {
    let Some(view) = heap.typed_view(id) else { return Ok(()) };
    let converted = coerce(view.kind, value, heap)?;
    if let Some(crate::runtime::heap::buffers::NumericKey::Index(index)) = crate::runtime::heap::buffers::numeric_key(key) {
        heap.typed_set_value(view, index, &converted);
    }
    Ok(())
}

fn finish_store(state: Vec<Value>, primitive: Value, heap: &mut Heap) -> NativeStep {
    let [Value::Object(id), Value::String(key), assigned] = &state[..] else { return NativeStep::Done(Value::Undefined) };
    match store_converted(heap, *id, &key.to_string(), &primitive) {
        Ok(()) => NativeStep::Done(assigned.clone()),
        Err(BuiltinError::Throw(thrown)) => NativeStep::Throw(thrown),
        Err(_) => NativeStep::Done(assigned.clone()),
    }
}

/// The typed array an ordinary object inherits `key` from, when `key` is a canonical numeric string
/// that nothing on the way owns.
pub(crate) fn inherited_element(id: usize, key: &str, heap: &Heap) -> Option<(usize, crate::runtime::heap::buffers::NumericKey)> {
    let numeric = crate::runtime::heap::buffers::numeric_key(key)?;
    if heap.is_proxy_object(id) {
        return None;
    }
    let mut current = id;
    while let Some(proto) = heap.get_proto(current) {
        if heap.is_proxy_object(proto) {
            return None;
        }
        if heap.typed_view(proto).is_some() {
            return Some((proto, numeric));
        }
        if heap.own_property_attrs(proto, key).is_some() {
            return None;
        }
        current = proto;
    }
    None
}

/// An assignment to a typed array's element that must convert `value` first, which may run script.
/// `None` when a plain store does it.
#[inline(never)]
pub(crate) fn element_store(id: usize, key: &str, value: &Value, heap: &mut Heap) -> Option<NativeStep> {
    let Some(view) = heap.typed_view(id) else {
        let (typed, numeric) = inherited_element(id, key, heap)?;
        let view = heap.typed_view(typed)?;
        return heap.typed_element_index(view, numeric).is_none().then(|| NativeStep::Done(value.clone()));
    };
    crate::runtime::heap::buffers::numeric_key(key)?;
    if native_call::is_object(value) {
        let state = vec![Value::Object(id), Value::String(JsStr::from(key.to_string())), value.clone()];
        return Some(native_call::to_primitive_with(value.clone(), native_call::Hint::Number, heap, state, finish_store));
    }
    let direct = if is_bigint(view.kind) { matches!(value, Value::BigInt(_)) } else { !matches!(value, Value::Symbol(_) | Value::BigInt(_)) };
    if direct {
        return None;
    }
    Some(match store_converted(heap, id, key, value) {
        Ok(()) => NativeStep::Done(value.clone()),
        Err(BuiltinError::Throw(thrown)) => NativeStep::Throw(thrown),
        Err(_) => NativeStep::Done(value.clone()),
    })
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

/// The script version of a `DataView` accessor, for a receiver or an argument the native one
/// cannot take: coercing an object runs script.
fn data_view_in_script(args: &[Value], write: bool, name: &str, heap: &Heap) -> Option<BuiltinError> {
    let callee = heap.generic_builtin(&format!("{}{name}", if write { "set" } else { "get" }))?;
    Some(BuiltinError::Invoke { callee, this_arg: args.first().cloned().unwrap_or(Value::Undefined), args: args.get(1..).unwrap_or(&[]).to_vec(), new_object: None })
}

/// `DataView.prototype.getFloat16` and `setFloat16`.
fn data_view_float16(args: &[Value], ctx: &mut BuiltinContext, write: bool) -> Result<Value, BuiltinError> {
    let heap = &mut *ctx.heap;
    let quiet = matches!(args.first(), Some(Value::Object(id)) if heap.data_view(*id).is_some())
        && !args.iter().skip(1).take(if write { 2 } else { 1 }).any(native_call::is_object);
    if !quiet && let Some(script) = data_view_in_script(args, write, "Float16", heap) {
        return Err(script);
    }
    let record = data_view_of(args, heap, if write { "setFloat16" } else { "getFloat16" })?;
    let index = to_index(args.get(1).unwrap_or(&Value::Undefined), heap, "DataView index")?;
    let value = match args.get(2) {
        Some(v) if write && matches!(v, Value::Symbol(_)) => return Err(type_error(heap, "Cannot convert a Symbol value to a number")),
        Some(v) if write => Some(to_number(v)),
        None if write => Some(f64::NAN),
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
        heap.edit_buffer_bytes(record.buffer, start, 2, |target| target.copy_from_slice(&bytes));
        return Ok(Value::Undefined);
    }
    let mut bytes = heap.array_buffer_bytes(record.buffer).and_then(|b| b.get(start..start + 2).map(<[u8]>::to_vec)).unwrap_or_default();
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

/// Coerces `values` from `index` on, running script for the objects among them, and makes the typed array.
fn coerce_from(kind: ElementKind, mut values: Vec<Value>, mut index: usize, heap: &mut Heap) -> NativeStep {
    while index < values.len() {
        if native_call::is_object(&values[index]) {
            let value = values[index].clone();
            return native_call::to_primitive(
                value,
                native_call::Hint::Number,
                heap,
                Box::new(move |primitive, heap| {
                    values[index] = primitive;
                    coerce_from(kind, values, index, heap)
                }),
            );
        }
        match coerce(kind, &values[index], heap) {
            Ok(coerced) => values[index] = coerced,
            Err(BuiltinError::Throw(thrown)) => return NativeStep::Throw(thrown),
            Err(_) => return NativeStep::Done(Value::Undefined),
        }
        index += 1;
    }
    NativeStep::Done(Value::Object(from_values(kind, &values, heap)))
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
        Value::Object(source) => {
            let source = *source;
            let step = super::array_generic::read_array_like(
                source,
                heap,
                Box::new(move |read, heap| {
                    let values = match read {
                        Value::Array(id) => heap.array_elements(id).map(<[Value]>::to_vec).unwrap_or_default(),
                        _ => Vec::new(),
                    };
                    if values.len().saturating_mul(kind.size()) > MAX_BYTES {
                        return NativeStep::Throw(super::error::range_error(&[Value::String(JsStr::from("Array buffer allocation failed".to_string()))], heap));
                    }
                    coerce_from(kind, values, 0, heap)
                }),
            );
            native_call::run(step, heap)
        }
        Value::Array(_) | Value::Set(_) => {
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
    let (byte_length, resizable) = (data.byte_len(), data.max_length.is_some());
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
        Some(Value::Object(id)) if heap.array_buffer_data(*id).is_some_and(|data| !data.shared) => Ok(*id),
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

/// The `ArrayBuffer.prototype` accessors.
pub fn ab_byte_length(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let id = this_buffer(args, ctx.heap, "byteLength")?;
    Ok(int_or_number(ctx.heap.array_buffer_data(id).map_or(0, |data| data.byte_len())))
}

pub fn ab_max_byte_length(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (id, data) = buffer_data(args, ctx.heap, "maxByteLength")?;
    if data.detached {
        return Ok(Value::Int(0));
    }
    Ok(int_or_number(data.max_length.unwrap_or_else(|| ctx.heap.array_buffer_data(id).map_or(0, |data| data.byte_len()))))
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
    let (byte_length, resizable) = (data.byte_len(), data.max_length.is_some());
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
    let bytes = data.byte_len();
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
    let Some(record) = record.filter(|_| !args.iter().skip(1).take(if write { 2 } else { 1 }).any(native_call::is_object)) else {
        return Err(data_view_in_script(args, write, kind.name().trim_end_matches("Array"), heap)
            .unwrap_or_else(|| type_error(heap, "DataView method called on incompatible receiver")));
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
        heap.edit_buffer_bytes(record.buffer, start, size, |target| target.copy_from_slice(&bytes));
        return Ok(Value::Undefined);
    }
    let mut bytes = heap.array_buffer_bytes(record.buffer).and_then(|b| b.get(start..start + size).map(<[u8]>::to_vec)).unwrap_or_default();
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

pub fn at(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let target = validate(args, ctx.heap, "at")?;
    let n = to_integer(args.get(1).unwrap_or(&Value::Undefined));
    let index = if n < 0.0 { target.length as f64 + n } else { n };
    Ok(if index < 0.0 || index >= target.length as f64 { Value::Undefined } else { ctx.heap.typed_get(target.view, index as usize) })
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
        _ => a.total_cmp(b),
    });
    for (i, n) in numbers.into_iter().enumerate() {
        heap.typed_set_number(view, i, n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx_call(heap: &mut Heap, f: fn(&[Value], &mut BuiltinContext) -> Result<Value, BuiltinError>, args: &[Value]) -> Value {
        let mut ctx = BuiltinContext { heap, program: None };
        f(args, &mut ctx).expect("builtin succeeds")
    }

    #[test]
    fn a_getter_on_an_array_like_source_is_read() {
        let mut heap = Heap::new();
        let source = heap.alloc_object();
        heap.set_prop(source, "length", Value::Int(2));
        heap.set_prop(source, "1", Value::Int(7));
        heap.define_js_accessor(source, "0", Some(Value::Builtin(crate::runtime::builtins::resolve("Math", "random").unwrap())), None);
        let mut ctx = BuiltinContext { heap: &mut heap, program: None };
        let result = uint8_array(&[Value::Object(source)], &mut ctx);
        assert!(matches!(result, Err(BuiltinError::Invoke { .. })));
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
        heap.resize_array_buffer(buffer, 9);
        assert_eq!(heap.get_prop(view, "length"), Value::Int(9));
    }

    #[test]
    fn a_typed_array_element_store_converts_its_value_once() {
        let result = crate::driver::Driver::run(
            "function main() { var n = 0; var a = new Uint8Array(2); a[0] = { valueOf() { n++; return 300; } }; a[5] = { valueOf() { n++; return 1; } }; var refused = 0; try { new BigInt64Array(1)[0] = 1; } catch (x) { refused = x instanceof TypeError ? 1 : 0; } return a[0] === 44 && n === 2 && refused ? 1 : 0; }",
        )
        .expect("run");
        assert_eq!(result, 1);
    }
}

#[cfg(test)]
mod inherited_tests {
    use crate::realm::Realm;

    #[test]
    fn out_of_range_store_on_inheriting_object_creates_nothing() {
        let mut realm = Realm::new();
        let host = crate::host::CliHost;
        let source = "function main() { var t = new Int32Array([0]); var r = Object.create(t); r[1] = 5; r[-1] = 5; r[0] = 7; if (r.hasOwnProperty(1) || r.hasOwnProperty(-1) || !r.hasOwnProperty(0) || t[0] !== 0) throw new Error('wrong'); } main();";
        assert!(realm.run_script(&host, source).is_ok());
    }
}
