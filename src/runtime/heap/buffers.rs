//! `ArrayBuffer` bytes and the typed views and `DataView`s over them.
//!
//! A buffer is an ordinary object whose bytes live here, keyed by its id.
//! A typed array is an ordinary object too: its integer-indexed elements
//! are read from and written to the viewed bytes (see `Heap::get_prop` and
//! `Heap::set_prop`), so every view of a buffer sees the same data.

use super::Heap;
use super::shared::SharedBlock;
use crate::runtime::Value;
use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// The element types of typed arrays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ElementKind {
    Int8,
    Uint8,
    Uint8Clamped,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Float16,
    Float32,
    Float64,
    BigInt64,
    BigUint64,
}

impl ElementKind {
    pub const ALL: [ElementKind; 12] = [
        ElementKind::Int8,
        ElementKind::Uint8,
        ElementKind::Uint8Clamped,
        ElementKind::Int16,
        ElementKind::Uint16,
        ElementKind::Int32,
        ElementKind::Uint32,
        ElementKind::Float16,
        ElementKind::Float32,
        ElementKind::Float64,
        ElementKind::BigInt64,
        ElementKind::BigUint64,
    ];

    pub fn size(self) -> usize {
        match self {
            Self::Int8 | Self::Uint8 | Self::Uint8Clamped => 1,
            Self::Int16 | Self::Uint16 | Self::Float16 => 2,
            Self::Int32 | Self::Uint32 | Self::Float32 => 4,
            Self::Float64 | Self::BigInt64 | Self::BigUint64 => 8,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Int8 => "Int8Array",
            Self::Uint8 => "Uint8Array",
            Self::Uint8Clamped => "Uint8ClampedArray",
            Self::Int16 => "Int16Array",
            Self::Uint16 => "Uint16Array",
            Self::Int32 => "Int32Array",
            Self::Uint32 => "Uint32Array",
            Self::Float16 => "Float16Array",
            Self::Float32 => "Float32Array",
            Self::Float64 => "Float64Array",
            Self::BigInt64 => "BigInt64Array",
            Self::BigUint64 => "BigUint64Array",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|k| *k == self).unwrap_or(0)
    }

    /// Reads one element from little-endian bytes.
    pub fn read(self, bytes: &[u8]) -> Value {
        let n = |i: usize| bytes.get(i).copied().unwrap_or(0);
        match self {
            Self::Int8 => Value::Int(i32::from(n(0) as i8)),
            Self::Uint8 | Self::Uint8Clamped => Value::Int(i32::from(n(0))),
            Self::Int16 => Value::Int(i32::from(i16::from_le_bytes([n(0), n(1)]))),
            Self::Uint16 => Value::Int(i32::from(u16::from_le_bytes([n(0), n(1)]))),
            Self::Int32 => Value::Int(i32::from_le_bytes([n(0), n(1), n(2), n(3)])),
            Self::Uint32 => {
                let v = u32::from_le_bytes([n(0), n(1), n(2), n(3)]);
                i32::try_from(v).map(Value::Int).unwrap_or(Value::Number(f64::from(v)))
            }
            Self::Float16 => Value::Number(f16_bits_to_f64(u16::from_le_bytes([n(0), n(1)]))),
            Self::Float32 => Value::Number(f64::from(f32::from_le_bytes([n(0), n(1), n(2), n(3)]))),
            Self::Float64 => Value::Number(f64::from_le_bytes([n(0), n(1), n(2), n(3), n(4), n(5), n(6), n(7)])),
            Self::BigInt64 => {
                let mut b = [0u8; 8];
                for (i, slot) in b.iter_mut().enumerate() {
                    *slot = n(i);
                }
                Value::BigInt(crate::runtime::bigint::BigInt::from_i64(i64::from_le_bytes(b)).to_decimal().into())
            }
            Self::BigUint64 => {
                let mut b = [0u8; 8];
                for (i, slot) in b.iter_mut().enumerate() {
                    *slot = n(i);
                }
                Value::BigInt(crate::runtime::bigint::BigInt::from_u64(u64::from_le_bytes(b)).to_decimal().into())
            }
        }
    }

    /// Converts a number as the spec's `ToInt8`/`ToUint8Clamp`/... do and
    /// returns its little-endian bytes.
    pub fn encode(self, number: f64) -> Vec<u8> {
        self.word(number).to_le_bytes()[..self.size()].to_vec()
    }

    /// The same bytes in the low end of a word.
    #[inline]
    fn word(self, number: f64) -> u64 {
        match self {
            Self::Int8 | Self::Uint8 => u64::from(to_uint32(number) as u8),
            Self::Uint8Clamped => u64::from(clamp_u8(number)),
            Self::Int16 | Self::Uint16 => u64::from(to_uint32(number) as u16),
            Self::Int32 | Self::Uint32 => u64::from(to_uint32(number)),
            Self::Float16 => u64::from(f64_to_f16_bits(number)),
            Self::Float32 => u64::from((number as f32).to_bits()),
            Self::Float64 => number.to_bits(),
            Self::BigInt64 | Self::BigUint64 => 0,
        }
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
pub(crate) fn f16_bits_to_f64(bits: u16) -> f64 {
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

/// `ToUint32`: modulo 2^32 of the truncated number; NaN and infinities are 0.
#[inline]
pub fn to_uint32(number: f64) -> u32 {
    let whole = number as i32;
    if f64::from(whole) == number {
        return whole as u32;
    }
    if !number.is_finite() {
        return 0;
    }
    number.trunc().rem_euclid(4_294_967_296.0) as u32
}

/// `ToUint8Clamp`: clamp to 0..=255, rounding half to even.
fn clamp_u8(number: f64) -> u8 {
    if number.is_nan() || number <= 0.0 {
        return 0;
    }
    if number >= 255.0 {
        return 255;
    }
    let floor = number.floor();
    let rounded = if number - floor > 0.5 || (number - floor == 0.5 && floor % 2.0 != 0.0) { floor + 1.0 } else { floor };
    rounded as u8
}

/// A typed array: `length` elements of `kind` from `offset` in `buffer`.
/// A length-tracking view (over a resizable buffer, no length given) has
/// `tracking` set and follows the buffer's size instead of `length`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TypedView {
    pub kind: ElementKind,
    pub buffer: usize,
    pub offset: usize,
    pub length: usize,
    pub tracking: bool,
}

/// A `DataView`: `length` bytes from `offset` in `buffer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DataViewRecord {
    pub buffer: usize,
    pub offset: usize,
    pub length: usize,
    pub tracking: bool,
}

/// An `ArrayBuffer`'s bytes and state. A detached buffer has no bytes.
#[derive(Debug, Default)]
pub struct BufferData {
    /// The bytes of a buffer held by this heap alone; empty for a shared one.
    pub bytes: Vec<u8>,
    /// The memory of a shared buffer, which other heaps may hold as well.
    pub block: Option<Arc<SharedBlock>>,
    /// `Some` for a resizable buffer: its `maxByteLength`.
    pub max_length: Option<usize>,
    pub detached: bool,
    /// A `SharedArrayBuffer`: never detached, and growable rather than resizable.
    pub shared: bool,
    /// Its bytes can no longer be written.
    pub immutable: bool,
}

impl BufferData {
    pub fn byte_len(&self) -> usize {
        self.block.as_ref().map_or(self.bytes.len(), |block| block.len())
    }
}

/// The element count of `view` over `buffer`, or `None` when the view is
/// out of bounds (its buffer was detached or shrank under it).
fn span_length(buffer: &BufferData, view: &TypedView) -> Option<usize> {
    if buffer.detached {
        return None;
    }
    let size = view.kind.size();
    let bytes = buffer.byte_len();
    if view.tracking {
        (view.offset <= bytes).then(|| (bytes - view.offset) / size)
    } else {
        (view.offset + view.length * size <= bytes).then_some(view.length)
    }
}

impl Heap {
    /// A new `ArrayBuffer` of `bytes`, not resizable.
    pub fn alloc_array_buffer(&mut self, bytes: Vec<u8>) -> usize {
        self.alloc_array_buffer_with_max(bytes, None)
    }

    /// A new `ArrayBuffer` of `bytes`; `max` makes it resizable.
    pub fn alloc_array_buffer_with_max(&mut self, bytes: Vec<u8>, max: Option<usize>) -> usize {
        self.alloc_buffer(bytes, max, false, self.realm.array_buffer_prototype_id)
    }

    pub fn alloc_buffer(&mut self, bytes: Vec<u8>, max: Option<usize>, shared: bool, prototype: Option<usize>) -> usize {
        let id = self.alloc_object_with_prototype(prototype);
        self.charge(bytes.len());
        let block = shared.then(|| {
            let block = SharedBlock::new(bytes.len(), max.unwrap_or(bytes.len())).unwrap_or_else(|| SharedBlock::new(0, 0).expect("an empty block"));
            block.write(0, &bytes);
            block
        });
        let bytes = if shared { Vec::new() } else { bytes };
        self.array_buffers.insert(id, BufferData { bytes, block, max_length: max, detached: false, shared, immutable: false });
        id
    }

    /// A `SharedArrayBuffer` over memory that another heap made.
    pub fn alloc_shared_over(&mut self, block: Arc<SharedBlock>, max: Option<usize>, prototype: Option<usize>) -> usize {
        let id = self.alloc_object_with_prototype(prototype);
        self.array_buffers.insert(id, BufferData { bytes: Vec::new(), block: Some(block), max_length: max, detached: false, shared: true, immutable: false });
        id
    }

    pub fn shared_block(&self, id: usize) -> Option<Arc<SharedBlock>> {
        self.array_buffers.get(&id).and_then(|buffer| buffer.block.clone())
    }

    pub fn set_buffer_immutable(&mut self, id: usize) {
        self.view_epoch += 1;
        if let Some(buffer) = self.array_buffers.get_mut(&id) {
            buffer.immutable = true;
        }
    }

    /// The bytes of a buffer; a shared buffer's are copied out.
    pub fn array_buffer_bytes(&self, id: usize) -> Option<Cow<'_, [u8]>> {
        self.array_buffers.get(&id).map(|b| match &b.block {
            Some(block) => Cow::Owned(block.read(0, block.len())),
            None => Cow::Borrowed(b.bytes.as_slice()),
        })
    }

    /// `length` bytes of a buffer from `start`, when they are all there; only a shared buffer's are copied.
    pub fn buffer_range(&self, id: usize, start: usize, length: usize) -> Option<Cow<'_, [u8]>> {
        let buffer = self.array_buffers.get(&id)?;
        let end = start.checked_add(length)?;
        match &buffer.block {
            Some(block) => (end <= block.len()).then(|| Cow::Owned(block.read(start, length))),
            None => buffer.bytes.get(start..end).map(Cow::Borrowed),
        }
    }

    /// The bytes of a buffer held by this heap alone, as a `Vec`.
    pub fn array_buffer_bytes_mut(&mut self, id: usize) -> Option<&mut Vec<u8>> {
        self.view_epoch += 1;
        self.array_buffers.get_mut(&id).filter(|b| b.block.is_none()).map(|b| &mut b.bytes)
    }

    /// Lets `edit` change `length` bytes of a buffer from `start`; nothing happens when they are not all there.
    pub fn edit_buffer_bytes(&mut self, id: usize, start: usize, length: usize, edit: impl FnOnce(&mut [u8])) {
        let Some(buffer) = self.array_buffers.get_mut(&id) else { return };
        if buffer.immutable || start.saturating_add(length) > buffer.byte_len() {
            return;
        }
        match &buffer.block {
            Some(block) => {
                let mut copy = block.read(start, length);
                edit(&mut copy);
                block.write(start, &copy);
            }
            None => edit(&mut buffer.bytes[start..start + length]),
        }
    }

    pub fn array_buffer_data(&self, id: usize) -> Option<&BufferData> {
        self.array_buffers.get(&id)
    }

    pub fn is_array_buffer(&self, id: usize) -> bool {
        self.array_buffers.contains_key(&id)
    }

    /// Detaches an ArrayBuffer: its bytes are gone and its length is zero.
    pub fn detach_array_buffer(&mut self, id: usize) {
        self.view_epoch += 1;
        if let Some(buffer) = self.array_buffers.get_mut(&id) {
            buffer.bytes = Vec::new();
            buffer.detached = true;
        }
    }

    pub fn resize_array_buffer(&mut self, id: usize, length: usize) {
        self.view_epoch += 1;
        if let Some(buffer) = self.array_buffers.get_mut(&id) {
            match &buffer.block {
                Some(block) => {
                    block.grow(length);
                }
                None => buffer.bytes.resize(length, 0),
            }
        }
    }

    /// The prototype typed arrays of `kind` get.
    pub fn set_typed_prototype(&mut self, kind: ElementKind, prototype: usize) {
        self.realm.typed_prototypes[kind.index()] = Some(prototype);
    }

    pub fn typed_prototype(&self, kind: ElementKind) -> Option<usize> {
        self.realm.typed_prototypes[kind.index()]
    }

    /// A new typed array over `buffer`.
    pub fn alloc_typed_view(&mut self, view: TypedView) -> usize {
        let id = self.alloc_object_with_prototype(self.typed_prototype(view.kind));
        self.typed_views.insert(id, view);
        id
    }

    pub fn typed_view(&self, id: usize) -> Option<TypedView> {
        self.typed_views.get(&id).copied()
    }

    /// The element count of a typed array now: 0 when out of bounds.
    pub fn typed_length(&self, view: TypedView) -> usize {
        self.array_buffers.get(&view.buffer).and_then(|b| span_length(b, &view)).unwrap_or(0)
    }

    /// The element count of a typed array, or `None` when it is out of bounds.
    pub fn typed_length_checked(&self, view: TypedView) -> Option<usize> {
        self.array_buffers.get(&view.buffer).and_then(|b| span_length(b, &view))
    }

    /// Element `index` of a typed array, `Undefined` out of range.
    pub fn typed_get(&self, view: TypedView, index: usize) -> Value {
        let Some(buffer) = self.array_buffers.get(&view.buffer) else { return Value::Undefined };
        match span_length(buffer, &view) {
            Some(length) if index < length => {}
            _ => return Value::Undefined,
        }
        let start = view.offset + index * view.kind.size();
        if let Some(block) = &buffer.block {
            let word = block.load(start, view.kind.size(), Ordering::Relaxed).to_le_bytes();
            return view.kind.read(&word);
        }
        match buffer.bytes.get(start..start + view.kind.size()) {
            Some(bytes) => view.kind.read(bytes),
            None => Value::Undefined,
        }
    }

    /// Whether `length` of typed array `id` is what the built-in getter gives.
    pub(super) fn has_builtin_typed_length(&self, id: usize) -> bool {
        static GETTER: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
        let expected = *GETTER.get_or_init(|| super::b("TypedArray", "ta_length"));
        matches!(self.accessor_getter(id, "length"), Some(Value::Builtin(found)) if found == expected)
    }

    /// An element of a typed array read by a number key, when it has one there.
    pub(super) fn typed_element(&self, id: usize, index: i32) -> Option<Value> {
        let view = self.typed_views.get(&id)?;
        let buffer = self.array_buffers.get(&view.buffer)?;
        let (index, size) = (usize::try_from(index).ok()?, view.kind.size());
        if buffer.block.is_some() || index >= span_length(buffer, view)? {
            return None;
        }
        let start = view.offset + index * size;
        buffer.bytes.get(start..start + size).map(|bytes| view.kind.read(bytes))
    }

    /// Writes a number to an element that is there. Returns whether it did.
    pub(super) fn replace_typed_element(&mut self, id: usize, index: i32, value: &Value) -> bool {
        let number = match value {
            Value::Int(whole) => f64::from(*whole),
            Value::Number(number) => *number,
            _ => return false,
        };
        let Some(view) = self.typed_views.get(&id) else { return false };
        let (Ok(index), size) = (usize::try_from(index), view.kind.size()) else { return false };
        if matches!(view.kind, ElementKind::BigInt64 | ElementKind::BigUint64) {
            return false;
        }
        let Some(buffer) = self.array_buffers.get_mut(&view.buffer) else { return false };
        if buffer.block.is_some() || buffer.immutable || span_length(buffer, view).is_none_or(|length| index >= length) {
            return false;
        }
        let start = view.offset + index * size;
        let Some(target) = buffer.bytes.get_mut(start..start + size) else { return false };
        target.copy_from_slice(&view.kind.word(number).to_le_bytes()[..size]);
        true
    }

    /// Writes a value as the element kind expects: BigInt kinds take BigInts, others numbers.
    /// Writes are ignored out of range.
    pub fn typed_set_value(&mut self, view: TypedView, index: usize, value: &Value) {
        match view.kind {
            ElementKind::BigInt64 | ElementKind::BigUint64 => {
                let word = match value {
                    Value::BigInt(s) => crate::runtime::bigint::BigInt::parse_radix(s, 10).map(|b| b.to_u64_wrapping()).unwrap_or(0),
                    _ => 0,
                };
                self.typed_store(view, index, &word.to_le_bytes());
            }
            _ => self.typed_set_number(view, index, crate::runtime::builtins::to_number(value)),
        }
    }

    pub fn typed_set_number(&mut self, view: TypedView, index: usize, number: f64) {
        self.typed_store(view, index, &view.kind.word(number).to_le_bytes()[..view.kind.size()]);
    }

    fn typed_store(&mut self, view: TypedView, index: usize, encoded: &[u8]) {
        let Some(buffer) = self.array_buffers.get_mut(&view.buffer) else { return };
        if buffer.immutable {
            return;
        }
        match span_length(buffer, &view) {
            Some(length) if index < length => {}
            _ => return,
        }
        let start = view.offset + index * view.kind.size();
        if let Some(block) = &buffer.block {
            let mut word = [0u8; 8];
            word[..encoded.len()].copy_from_slice(encoded);
            block.store(start, encoded.len(), u64::from_le_bytes(word), Ordering::Relaxed);
            return;
        }
        if let Some(target) = buffer.bytes.get_mut(start..start + encoded.len()) {
            target.copy_from_slice(encoded);
        }
    }

    pub fn data_view_prototype(&self) -> Option<usize> {
        self.realm.data_view_prototype_id
    }

    pub fn alloc_data_view(&mut self, record: DataViewRecord, prototype: Option<usize>) -> usize {
        let id = self.alloc_object_with_prototype(prototype);
        self.data_views.insert(id, record);
        id
    }

    pub fn data_view(&self, id: usize) -> Option<DataViewRecord> {
        self.data_views.get(&id).copied()
    }
}

pub(crate) fn int_or_number(n: usize) -> Value {
    i32::try_from(n).map(Value::Int).unwrap_or(Value::Number(n as f64))
}

/// A canonical array index key (`"0"`, `"17"`, not `"01"`).
pub(crate) fn index_key(key: &str) -> Option<usize> {
    let first = key.as_bytes().first()?;
    if !first.is_ascii_digit() || key.len() > 1 && *first == b'0' {
        return None;
    }
    key.parse().ok()
}

/// A key a typed array treats as a number (`CanonicalNumericIndexString`): a valid index
/// when it is a whole number of an element, otherwise one no element can have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NumericKey {
    Index(usize),
    Invalid,
}

pub(crate) fn numeric_key(key: &str) -> Option<NumericKey> {
    let first = *key.as_bytes().first()?;
    if !(first.is_ascii_digit() || matches!(first, b'-' | b'I' | b'N')) {
        return None;
    }
    if let Some(index) = index_key(key) {
        return Some(NumericKey::Index(index));
    }
    let canonical = key == "-0" || crate::runtime::value::number_to_js_string(crate::runtime::builtins::string_to_number(key)) == key;
    canonical.then_some(NumericKey::Invalid)
}

impl Heap {
    /// The element a numeric key names in a typed array that is in bounds, if it does.
    pub(crate) fn typed_element_index(&self, view: TypedView, key: NumericKey) -> Option<usize> {
        match key {
            NumericKey::Index(index) if index < self.typed_length(view) => Some(index),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn typed_length_follows_changed_getter_and_buffer() {
        let result = crate::driver::Driver::run(
            "function main() { var b = new ArrayBuffer(4, { maxByteLength: 8 }), a = new Uint8Array(b), ok = 1; function len() { var n = 0; for (var i = 0; i < 9; i++) n = a.length; return n; } if (len() !== 4) ok = 0; b.resize(8); if (len() !== 8) ok = 0; a[7] = 257; a[8] = 1; if (a[7] !== 1 || a[8] !== undefined) ok = 0; Object.defineProperty(Uint8Array.prototype, 'length', { get() { return 1; }, configurable: true }); if (len() !== 1) ok = 0; delete Uint8Array.prototype.length; return len() === 8 ? ok : 0; }",
        )
        .expect("run");
        assert_eq!(result, 1);
    }

    #[test]
    fn range_of_shared_and_own_buffer_stops_at_its_end() {
        let mut heap = crate::runtime::Heap::new();
        for shared in [false, true] {
            let id = heap.alloc_buffer(vec![1, 2, 3, 4], None, shared, None);
            assert_eq!(heap.buffer_range(id, 1, 2).as_deref(), Some(&[2u8, 3][..]));
            assert_eq!(heap.buffer_range(id, 3, 2), None);
            assert_eq!(heap.buffer_range(id, usize::MAX, 2), None);
        }
    }

    #[test]
    fn half_floats_round_sort_and_stay_out_of_atomics() {
        let result = crate::driver::Driver::run(
            "function main() { var a = new Float16Array([1.0009765625, 1.00048828125, 65519, 65520, -0, 5.960464477539063e-8, NaN, 0.1]), ok = 1; if (a.join() !== '1.0009765625,1,65504,Infinity,0,' + a[5] + ',NaN,0.0999755859375') ok = 0; if (a[5] !== Math.pow(2, -24) || !Object.is(a[4], -0) || a.BYTES_PER_ELEMENT !== 2 || a.byteLength !== 16) ok = 0; a.sort(); if (!Object.is(a[0], -0) || a[7] === a[7] || a[6] !== Infinity) ok = 0; if (new DataView(new Float16Array([1.5]).buffer).getUint16(0, true) !== 0x3e00) ok = 0; try { Atomics.load(a, 0); ok = 0; } catch (e) { if (!(e instanceof TypeError)) ok = 0; } if (Atomics.add(new BigInt64Array(1), 0, 3n) !== 0n) ok = 0; try { new Float16Array([1n]); ok = 0; } catch (e) {} return ok; }",
        )
        .expect("run");
        assert_eq!(result, 1);
    }
}
