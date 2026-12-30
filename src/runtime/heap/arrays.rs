use super::{Heap, MAX_ARRAY_LENGTH};
use crate::runtime::Value;
use std::collections::BTreeMap;
use crate::fast_hash::HashMap;

/// What an array has beyond ordinary arrays: element attributes other than
/// the default, a read-only `length`, and a closed (non-extensible) array.
/// Only arrays that need one have an entry in `Heap::array_attrs`.
#[derive(Clone, Debug)]
pub(crate) struct ArrayAttrs {
    /// Attributes of present elements that are not the default ones.
    pub(crate) elements: BTreeMap<usize, u8>,
    /// Getter and setter of the elements that are accessors; their value slot holds `undefined`.
    pub(crate) accessors: BTreeMap<usize, (Value, Value)>,
    pub(crate) length_writable: bool,
    pub(crate) extensible: bool,
}

impl Default for ArrayAttrs {
    fn default() -> Self {
        ArrayAttrs { elements: BTreeMap::new(), accessors: BTreeMap::new(), length_writable: true, extensible: true }
    }
}

/// The missing elements of one array, as disjoint half-open index ranges.
/// An index inside a range is a hole: the element slot holds `undefined`
/// but the array has no property there.
#[derive(Clone, Debug, Default)]
pub(crate) struct HoleSet {
    /// range start -> range end (exclusive)
    ranges: BTreeMap<usize, usize>,
}

impl HoleSet {
    pub(crate) fn contains(&self, index: usize) -> bool {
        self.ranges
            .range(..=index)
            .next_back()
            .is_some_and(|(_, &end)| index < end)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// Marks `start..end` as holes, merging with any ranges they touch.
    pub(crate) fn insert_range(&mut self, start: usize, end: usize) {
        if start >= end {
            return;
        }
        let (mut lo, mut hi) = (start, end);
        let touching: Vec<(usize, usize)> = self
            .ranges
            .range(..=end)
            .rev()
            .take_while(|(_, e)| **e >= start)
            .map(|(&s, &e)| (s, e))
            .collect();
        for (s, e) in touching {
            lo = lo.min(s);
            hi = hi.max(e);
            self.ranges.remove(&s);
        }
        self.ranges.insert(lo, hi);
    }

    /// The index is no longer a hole (it was assigned).
    pub(crate) fn remove_index(&mut self, index: usize) {
        self.remove_range(index, index + 1);
    }

    /// Indices in `start..end` stop being holes.
    pub(crate) fn remove_range(&mut self, start: usize, end: usize) {
        if start >= end {
            return;
        }
        let overlapping: Vec<(usize, usize)> = self
            .ranges
            .range(..end)
            .rev()
            .take_while(|(_, e)| **e > start)
            .map(|(&s, &e)| (s, e))
            .collect();
        for (s, e) in overlapping {
            self.ranges.remove(&s);
            if s < start {
                self.ranges.insert(s, start);
            }
            if e > end {
                self.ranges.insert(end, e);
            }
        }
    }

    /// Every index from `length` on stops being a hole (the array shrank).
    pub(crate) fn truncate(&mut self, length: usize) {
        self.remove_range(length, usize::MAX);
    }

    /// Moves every hole by `delta` positions, dropping any that leave `0..`.
    pub(crate) fn shift(&mut self, delta: isize) {
        let moved: Vec<(usize, usize)> = self
            .ranges
            .iter()
            .filter_map(|(&s, &e)| {
                let s2 = s as isize + delta;
                let e2 = e as isize + delta;
                if e2 <= 0 {
                    None
                } else {
                    Some((s2.max(0) as usize, e2 as usize))
                }
            })
            .collect();
        self.ranges.clear();
        for (s, e) in moved {
            self.insert_range(s, e);
        }
    }

    /// Mirrors the holes of an array of `length` elements being reversed.
    pub(crate) fn reverse(&mut self, length: usize) {
        let mirrored: Vec<(usize, usize)> = self.ranges.iter().map(|(&s, &e)| (length - e, length - s)).collect();
        self.ranges.clear();
        for (s, e) in mirrored {
            self.insert_range(s, e);
        }
    }
}

impl Heap {
    pub fn alloc_array(&mut self) -> usize {
        self.charge(Self::OBJECT_BYTES);
        let id = super::place(&mut self.arrays, &mut self.free.arrays, Vec::new());
        self.note_home(0, id);
        id
    }

    /// An array of these elements.
    pub(crate) fn alloc_array_of(&mut self, elements: Vec<Value>) -> usize {
        self.charge(Self::OBJECT_BYTES + elements.len() * Self::ELEMENT_BYTES);
        let id = super::place(&mut self.arrays, &mut self.free.arrays, elements);
        self.note_home(0, id);
        id
    }

    /// Whether `index` of an array is a hole (missing, not an `undefined`).
    pub fn array_is_hole(&self, array_id: usize, index: usize) -> bool {
        self.array_holes.get(&array_id).is_some_and(|holes| holes.contains(index))
    }

    /// An array element read by a number key, when the array has it in place.
    #[inline(always)]
    pub(crate) fn element(&self, obj: &Value, key: &Value) -> Option<Value> {
        let (id, index) = match (obj, key) {
            (Value::Array(id), Value::Int(index)) => (id, index),
            (Value::Object(id), Value::Int(index)) => return self.typed_element(*id, *index),
            (Value::String(text), Value::Int(index)) => return text.char_at(usize::try_from(*index).ok()?).map(Value::String),
            _ => return None,
        };
        if !self.array_attrs.is_empty() && self.array_has_accessors(*id) {
            return None;
        }
        let index = usize::try_from(*index).ok()?;
        let value = self.arrays.get(*id)?.get(index)?;
        if matches!(value, Value::Undefined) && self.array_has_holes(*id) && self.array_is_hole(*id, index) {
            return None;
        }
        Some(value.clone())
    }

    /// Replaces an array element in place. Returns whether it did; a hole is left
    /// to the full path.
    #[inline(always)]
    pub(crate) fn replace_element(&mut self, obj: &Value, key: &Value, value: &Value) -> bool {
        let (id, index) = match (obj, key) {
            (Value::Array(id), Value::Int(index)) => (id, index),
            (Value::Object(id), Value::Int(index)) => return self.replace_typed_element(*id, *index, value),
            _ => return false,
        };
        let Ok(index) = usize::try_from(*index) else { return false };
        if self.array_has_holes(*id) || (!self.array_attrs.is_empty() && self.array_attrs.contains_key(id)) {
            return false;
        }
        let Some(slot) = self.arrays.get_mut(*id).and_then(|elements| elements.get_mut(index)) else { return false };
        *slot = value.clone();
        true
    }

    #[inline(always)]
    /// The elements of an array that has every one of them, as data.
    pub(crate) fn plain_elements(&self, array_id: usize) -> Option<&[Value]> {
        if self.array_has_holes(array_id) || !self.array_attrs.is_empty() && self.array_attrs.contains_key(&array_id) {
            return None;
        }
        self.array_elements(array_id)
    }

    /// Whether the array has no `constructor` or prototype of its own, so it inherits `Array.prototype`'s.
    pub(crate) fn array_inherits_constructor(&self, array_id: usize) -> bool {
        self.array_props.get(&array_id).is_none_or(|properties| !properties.contains_key("constructor")) && self.exotic_prototype(&Value::Array(array_id)).is_none()
    }

    #[inline(always)]
    pub(crate) fn array_restricted(&self, array_id: usize) -> bool {
        !self.array_attrs.is_empty() && self.array_attrs.contains_key(&array_id)
    }

    pub(crate) fn array_attrs_is_empty(&self) -> bool {
        self.array_attrs.is_empty()
    }

    /// Whether any element of the array is an accessor.
    #[inline]
    pub(crate) fn array_has_accessors(&self, array_id: usize) -> bool {
        self.array_attrs.get(&array_id).is_some_and(|attrs| !attrs.accessors.is_empty())
    }

    /// The getter and setter of an accessor element.
    pub fn array_accessor(&self, array_id: usize, index: usize) -> Option<(Value, Value)> {
        if self.array_attrs.is_empty() {
            return None;
        }
        self.array_attrs.get(&array_id)?.accessors.get(&index).cloned()
    }

    /// The accessor an array element read or write by this key meets.
    #[inline]
    pub fn array_index_accessor(&self, obj: &Value, key: &str) -> Option<(Value, Value)> {
        let Value::Array(id) = obj else { return None };
        if self.array_attrs.is_empty() {
            return None;
        }
        self.array_accessor(*id, key.parse::<usize>().ok()?)
    }

    /// Makes element `index` an accessor with these attributes.
    pub(crate) fn define_array_accessor(&mut self, array_id: usize, index: usize, get: Value, set: Value, attrs: u8) {
        self.write_array_index(array_id, index, Value::Undefined);
        let entry = self.array_attrs_mut(array_id);
        entry.elements.insert(index, attrs);
        entry.accessors.insert(index, (get.clone(), set.clone()));
        let holder = self.accessor_holder_or_new(array_id);
        self.define_js_accessor(holder, &index.to_string(), Some(get), Some(set));
    }

    fn accessor_holder_or_new(&mut self, array_id: usize) -> usize {
        if let Some(holder) = self.array_accessor_holders.get(&array_id) {
            return *holder;
        }
        let holder = self.alloc_object_with_prototype(None);
        self.array_accessor_holders.insert(array_id, holder);
        holder
    }

    /// The accessor of a named (non-index) own property of an array.
    pub fn array_named_accessor(&self, array_id: usize, key: &str) -> Option<(Value, Value)> {
        let holder = self.array_accessor_holder(array_id)?;
        self.own_js_accessor(holder, key)
    }

    /// Makes a named own property of an array an accessor.
    pub(crate) fn define_array_named_accessor(&mut self, array_id: usize, key: &str, get: Value, set: Value, attrs: u8) {
        self.define_array_named(array_id, key, Value::Undefined, attrs & !super::property_map::attr::WRITABLE);
        let holder = self.accessor_holder_or_new(array_id);
        self.define_js_accessor(holder, key, Some(get), Some(set));
    }

    fn forget_array_named_accessor(&mut self, array_id: usize, key: &str) {
        if let Some(holder) = self.array_accessor_holder(array_id) {
            self.delete_js_accessor(holder, key);
        }
    }

    /// Forgets the accessor of element `index`, if it is one.
    fn forget_array_accessor(&mut self, array_id: usize, index: usize) {
        let Some(attrs) = self.array_attrs.get_mut(&array_id) else { return };
        if attrs.accessors.remove(&index).is_some()
            && let Some(holder) = self.array_accessor_holders.get(&array_id).copied()
        {
            self.delete_js_accessor(holder, &index.to_string());
        }
    }

    /// The object that holds the accessors of an array's elements.
    pub(crate) fn array_accessor_holder(&self, array_id: usize) -> Option<usize> {
        if self.array_accessor_holders.is_empty() {
            return None;
        }
        self.array_accessor_holders.get(&array_id).copied()
    }

    pub(crate) fn array_has_holes(&self, array_id: usize) -> bool {
        !self.array_holes.is_empty() && self.array_holes.get(&array_id).is_some_and(|holes| !holes.is_empty())
    }

    /// Marks one index of an array as a hole.
    pub fn array_mark_hole(&mut self, array_id: usize, index: usize) {
        self.array_holes.entry(array_id).or_default().insert_range(index, index + 1);
    }

    /// Marks every index from `start` to the end of the array as a hole.
    pub fn array_mark_holes_from(&mut self, array_id: usize, start: usize) {
        let length = self.array_len(array_id);
        if start < length {
            self.array_holes.entry(array_id).or_default().insert_range(start, length);
        }
    }

    /// Whether iterating `array_id` reaches the builtin `expected` through
    /// `Array.prototype[Symbol.iterator]`: no own or subclass override.
    pub fn array_iterates_with_builtin(&self, array_id: usize, expected: u32) -> bool {
        if self.array_props.get(&array_id).is_some_and(|props| props.contains_key("Symbol.iterator")) {
            return false;
        }
        let own = if self.exotic_prototypes.is_empty() { None } else { self.exotic_prototype(&Value::Array(array_id)) };
        if own.is_some() && !self.is_list(array_id) {
            return false;
        }
        let Some(proto) = own.or(self.array_prototype_id) else { return false };
        matches!(self.get_prop(proto, "Symbol.iterator"), Value::Builtin(found) if found == expected) && self.array_iterator_next_is_builtin()
    }

    fn array_iterator_next_is_builtin(&self) -> bool {
        let Some(iterator_proto) = self.iterator_prototype(crate::runtime::builtins::iterator::IteratorKind::Array) else { return false };
        static NEXT: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
        let builtin = *NEXT.get_or_init(|| crate::runtime::builtins::resolve("Iterator", "arrayNext"));
        matches!(self.get_prop(iterator_proto, "next"), Value::Builtin(found) if Some(found) == builtin)
    }

    #[inline(always)]
    pub fn get_array_prop(&self, array_id: usize, key: &str) -> Value {
        if let Some(elements) = self.arrays.get(array_id) {
            if key.as_bytes() == b"length" {
                return Self::length_value(self.array_len(array_id));
            }
            if let Ok(index) = key.parse::<usize>() {
                if index < elements.len() && !(matches!(elements[index], Value::Undefined) && self.array_is_hole(array_id, index)) {
                    return elements[index].clone();
                }
                if let Some(properties) = self.array_props.get(&array_id)
                    && let Some(value) = properties.get(key)
                {
                    return value.clone();
                }
            }
            if let Some(properties) = self.array_props.get(&array_id)
                && let Some(value) = properties.get(key)
            {
                return value.clone();
            }
        }
        if let Some(proto) = self.exotic_prototype(&Value::Array(array_id)) {
            return self.get_prop(proto, key);
        }
        if let Some(array_prototype_id) = self.array_prototype_id {
            return self.get_prop(array_prototype_id, key);
        }
        Value::Undefined
    }

    /// Deletes an own property. Returns false for a non-configurable one.
    pub fn delete_array_prop(&mut self, array_id: usize, key: &str) -> bool {
        self.touch_prop_key(key);
        if key == "length" {
            return false;
        }
        let flags = |attr: u8| attr & super::property_map::attr::CONFIGURABLE == 0;
        if let Some(index) = key.parse::<usize>().ok().filter(|index| *index < MAX_ARRAY_LENGTH) {
            if !self.array_has_own_property(array_id, key) {
                return true;
            }
            if self.array_attrs.get(&array_id).and_then(|attrs| attrs.elements.get(&index)).is_some_and(|attr| flags(*attr)) {
                return false;
            }
            self.forget_array_accessor(array_id, index);
            if let Some(attrs) = self.array_attrs.get_mut(&array_id) {
                attrs.elements.remove(&index);
            }
            if let Some(elements) = self.arrays.get_mut(array_id)
                && index < elements.len()
            {
                elements[index] = Value::Undefined;
                self.array_holes.entry(array_id).or_default().insert_range(index, index + 1);
            }
            true
        } else if let Some(properties) = self.array_props.get_mut(&array_id) {
            if properties.attrs(key).is_some_and(flags) {
                return false;
            }
            properties.remove(key);
            self.forget_array_named_accessor(array_id, key);
            true
        } else {
            true
        }
    }

    pub fn set_array_prop(&mut self, array_id: usize, key: &str, value: Value) {
        self.touch_prop_key(key);
        if self.array_write_refused(array_id, key) {
            return;
        }
        if !self.arrays.get(array_id).is_some() {
            return;
        }
        if key == "length" {
            let length_value = match value {
                Value::Int(length) => Some(i64::from(length)),
                Value::Number(length) if length.fract() == 0.0 && length >= 0.0 && length <= u32::MAX as f64 => Some(length as i64),
                _ => None,
            };
            if let Some(length_value) = length_value
                && length_value >= 0
            {
                let next_length = self.array_truncation_floor(array_id, length_value as usize);
                self.resize_array(array_id, next_length);
            }
            return;
        }
        if let Ok(index) = key.parse::<usize>() {
            if index < MAX_ARRAY_LENGTH {
                self.write_array_index(array_id, index, value);
            } else {
                self.array_props.entry(array_id).or_default().insert(key, value);
                if Self::far_index(key).is_some() {
                    self.note_far_index(array_id, index);
                }
            }
        } else {
            self.array_props.entry(array_id).or_default().insert(key, value);
        }
    }

    /// Writes an element, growing the array with holes as needed. No attribute checks.
    fn write_array_index(&mut self, array_id: usize, index: usize, value: Value) {
        let Some(elements) = self.arrays.get_mut(array_id) else { return };
        let old_length = elements.len();
        if index >= old_length {
            elements.resize(index + 1, Value::Undefined);
            if index > old_length {
                self.array_holes.entry(array_id).or_default().insert_range(old_length, index);
            }
        }
        if let Some(elements) = self.arrays.get_mut(array_id) {
            elements[index] = value;
        }
        if let Some(holes) = self.array_holes.get_mut(&array_id) {
            holes.remove_index(index);
        }
    }

    /// Sets the length: grows with holes, or shrinks.
    fn resize_array(&mut self, array_id: usize, next_length: usize) {
        let previous = self.array_len(array_id);
        let Some(elements) = self.arrays.get_mut(array_id) else { return };
        let old_length = elements.len();
        let dense = if next_length > MAX_ARRAY_LENGTH { old_length } else { next_length };
        elements.resize(dense, Value::Undefined);
        if dense > old_length {
            self.array_holes.entry(array_id).or_default().insert_range(old_length, dense);
        } else if let Some(holes) = self.array_holes.get_mut(&array_id) {
            holes.truncate(dense);
        }
        if next_length < previous && previous > MAX_ARRAY_LENGTH {
            self.drop_far_elements(array_id, next_length);
        }
        self.set_extent(array_id, next_length);
        let cut: Vec<usize> = self.array_attrs.get(&array_id).map(|attrs| attrs.accessors.range(next_length..).map(|(index, _)| *index).collect()).unwrap_or_default();
        for index in cut {
            self.forget_array_accessor(array_id, index);
        }
        if let Some(attrs) = self.array_attrs.get_mut(&array_id) {
            attrs.elements.retain(|index, _| *index < next_length);
        }
    }

    /// A shrink stops above the highest non-configurable element: those cannot go.
    fn array_truncation_floor(&self, array_id: usize, requested: usize) -> usize {
        let Some(attrs) = self.array_attrs.get(&array_id) else { return requested };
        let dense = attrs
            .elements
            .iter()
            .filter(|(index, flags)| **index >= requested && **flags & super::property_map::attr::CONFIGURABLE == 0)
            .map(|(index, _)| index + 1)
            .max()
            .unwrap_or(requested);
        if self.array_extent.is_empty() || !self.array_extent.contains_key(&array_id) {
            return dense;
        }
        let far = self.array_props.get(&array_id).into_iter().flat_map(|properties| properties.iter_with_attrs()).filter_map(|(key, _, flags)| {
            let index = Self::far_index(key)?;
            (index >= requested && flags & super::property_map::attr::CONFIGURABLE == 0).then_some(index + 1)
        });
        far.chain([dense]).max().unwrap_or(dense)
    }

    /// Whether cutting `array_id` to `requested` elements leaves a non-configurable element behind.
    pub(crate) fn array_truncation_blocked(&self, array_id: usize, requested: usize) -> bool {
        requested < self.array_len(array_id) && self.array_truncation_floor(array_id, requested) > requested
    }

    /// Whether a plain write to `key` must be refused: a read-only element or
    /// length, or a new element on a closed array.
    pub(crate) fn array_write_refused(&self, array_id: usize, key: &str) -> bool {
        use super::property_map::attr::WRITABLE;
        if self.array_attrs.is_empty() && self.array_props.is_empty() {
            return false;
        }
        let attrs = self.array_attrs.get(&array_id);
        let extensible = attrs.is_none_or(|attrs| attrs.extensible);
        if key == "length" {
            return attrs.is_some_and(|attrs| !attrs.length_writable);
        }
        let Ok(index) = key.parse::<usize>() else {
            return match self.array_named_attrs(array_id, key) {
                Some(flags) => flags & WRITABLE == 0,
                None => !extensible,
            };
        };
        if let Some(far) = Self::far_index(key) {
            return match self.array_named_attrs(array_id, key) {
                Some(flags) => flags & WRITABLE == 0,
                None => !extensible || (far >= self.array_len(array_id) && attrs.is_some_and(|attrs| !attrs.length_writable)),
            };
        }
        let Some(attrs) = attrs else { return false };
        let present = self.arrays.get(array_id).is_some_and(|elements| index < elements.len()) && !self.array_is_hole(array_id, index);
        if present {
            attrs.accessors.contains_key(&index) || attrs.elements.get(&index).is_some_and(|flags| flags & WRITABLE == 0)
        } else {
            !attrs.extensible || (index >= self.array_len(array_id) && !attrs.length_writable)
        }
    }

    pub fn array_push(&mut self, array_id: usize, value: Value) {
        self.charge(Self::ELEMENT_BYTES + Self::value_bytes(&value));
        if let Some(elements) = self.arrays.get_mut(array_id) {
            elements.push(value);
        }
    }

    pub fn array_push_values(&mut self, array_id: usize, values: &[Value]) -> i32 {
        for value in values {
            self.charge(Self::ELEMENT_BYTES + Self::value_bytes(value));
        }
        if let Some(elements) = self.arrays.get_mut(array_id) {
            elements.extend(values.iter().cloned());
            elements.len() as i32
        } else {
            0
        }
    }

    /// Appends the elements of `from` as its iterator gives them, when that is the built-in one.
    pub(crate) fn append_plain(&mut self, into: usize, from: usize) -> bool {
        thread_local! {
            static VALUES: Option<u32> = crate::runtime::builtins::resolve("Array", "values");
        }
        let Some(values) = VALUES.with(|values| *values) else { return false };
        if self.plain_elements(from).is_none() || !self.array_iterates_with_builtin(from, values | self.realm_tag()) {
            return false;
        }
        let elements = self.plain_elements(from).unwrap_or(&[]).to_vec();
        self.charge(elements.iter().map(|value| Self::ELEMENT_BYTES + Self::value_bytes(value)).sum());
        if let Some(target) = self.arrays.get_mut(into) {
            target.extend(elements);
        }
        true
    }

    pub fn array_len(&self, array_id: usize) -> usize {
        let dense = self.arrays.get(array_id).map_or(0, |elements| elements.len());
        if self.array_extent.is_empty() {
            return dense;
        }
        self.array_extent.get(&array_id).map_or(dense, |&extent| extent.max(dense))
    }

    /// The index a key names when the array keeps it beyond its elements, as a named property.
    pub(crate) fn far_index(key: &str) -> Option<usize> {
        let index = super::property_map::array_index(key)? as usize;
        (index >= MAX_ARRAY_LENGTH && index < u32::MAX as usize).then_some(index)
    }

    fn note_far_index(&mut self, array_id: usize, index: usize) {
        if index >= self.array_len(array_id) {
            self.array_extent.insert(array_id, index + 1);
            self.array_attrs_mut(array_id);
        }
    }

    fn set_extent(&mut self, array_id: usize, length: usize) {
        let dense = self.arrays.get(array_id).map_or(0, |elements| elements.len());
        if length > dense {
            self.array_extent.insert(array_id, length);
            self.array_attrs_mut(array_id);
        } else {
            self.array_extent.remove(&array_id);
        }
    }

    fn drop_far_elements(&mut self, array_id: usize, from: usize) {
        let Some(properties) = self.array_props.get(&array_id) else { return };
        let cut: Vec<String> = properties.keys().filter(|key| Self::far_index(key).is_some_and(|index| index >= from)).map(str::to_string).collect();
        for key in cut {
            if let Some(properties) = self.array_props.get_mut(&array_id) {
                properties.remove(&key);
            }
            self.forget_array_named_accessor(array_id, &key);
        }
    }

    /// The length a value of `length` is read as.
    pub(crate) fn length_value(length: usize) -> Value {
        if length <= i32::MAX as usize { Value::Int(length as i32) } else { Value::Number(length as f64) }
    }

    pub fn array_pop(&mut self, array_id: usize) -> Value {
        if let Some(elements) = self.arrays.get_mut(array_id) {
            let length = elements.len();
            let value = elements.pop().unwrap_or(Value::Undefined);
            if length > 0
                && let Some(holes) = self.array_holes.get_mut(&array_id)
            {
                holes.truncate(length - 1);
            }
            value
        } else {
            Value::Undefined
        }
    }

    pub fn array_shift(&mut self, array_id: usize) -> Value {
        if let Some(elements) = self.arrays.get_mut(array_id) {
            if elements.is_empty() {
                Value::Undefined
            } else {
                let value = elements.remove(0);
                if let Some(holes) = self.array_holes.get_mut(&array_id) {
                    holes.remove_index(0);
                    holes.shift(-1);
                }
                value
            }
        } else {
            Value::Undefined
        }
    }

    pub fn array_unshift(&mut self, array_id: usize, values: &[Value]) -> i32 {
        if let Some(elements) = self.arrays.get_mut(array_id) {
            for value in values.iter().rev() {
                elements.insert(0, value.clone());
            }
            if let Some(holes) = self.array_holes.get_mut(&array_id) {
                holes.shift(values.len() as isize);
            }
            elements.len() as i32
        } else {
            0
        }
    }

    pub fn array_reverse(&mut self, array_id: usize) {
        if let Some(elements) = self.arrays.get_mut(array_id) {
            let length = elements.len();
            elements.reverse();
            if let Some(holes) = self.array_holes.get_mut(&array_id) {
                holes.reverse(length);
            }
        }
    }

    pub fn array_fill(&mut self, array_id: usize, value: Value, start: usize, end: usize) {
        if let Some(elements) = self.arrays.get_mut(array_id) {
            let length = elements.len();
            let end_index = end.min(length);
            for index in start..end_index {
                elements[index] = value.clone();
            }
            if let Some(holes) = self.array_holes.get_mut(&array_id) {
                holes.remove_range(start, end_index);
            }
        }
    }

    /// Replaces the elements wholesale. The new elements are all present.
    pub fn array_splice(&mut self, array_id: usize, elements: Vec<Value>) {
        if let Some(array_elements) = self.arrays.get_mut(array_id) {
            *array_elements = elements;
            self.array_holes.remove(&array_id);
        }
    }

    /// Puts `items` where `range` was, and returns what was there.
    pub fn array_replace(&mut self, array_id: usize, range: std::ops::Range<usize>, items: &[Value]) -> Vec<Value> {
        let Some(elements) = self.arrays.get_mut(array_id) else { return Vec::new() };
        let removed = elements.splice(range, items.iter().cloned()).collect();
        if elements.capacity() > 64 && elements.len() < elements.capacity() / 4 {
            elements.shrink_to_fit();
        }
        self.array_holes.remove(&array_id);
        removed
    }

    pub fn array_has_property(&self, array_id: usize, key: &str) -> bool {
        if let Some(elements) = self.arrays.get(array_id) {
            if key == "length" {
                return true;
            }
            if let Ok(index) = key.parse::<usize>()
                && index < elements.len()
                && !self.array_is_hole(array_id, index)
            {
                return true;
            }
            if let Some(properties) = self.array_props.get(&array_id)
                && properties.contains_key(key)
            {
                return true;
            }
        }
        if let Some(proto) = self.exotic_prototype(&Value::Array(array_id)) {
            return self.object_has_property(proto, key);
        }
        if let Some(array_prototype_id) = self.array_prototype_id {
            return self.object_has_property(array_prototype_id, key);
        }
        false
    }

    /// The keys of every expando property of an array, in insertion order.
    pub fn array_named_keys(&self, array_id: usize) -> Vec<String> {
        self.array_props.get(&array_id).map(|properties| properties.keys().map(str::to_string).collect()).unwrap_or_default()
    }

    /// The enumerable expando properties of an array (not its indices), in
    /// insertion order, with their values.
    pub fn array_own_properties(&self, array_id: usize) -> Vec<(String, Value)> {
        self.array_props
            .get(&array_id)
            .map(|properties| {
                properties
                    .iter_with_attrs()
                    .filter(|(_, _, attrs)| attrs & super::property_map::attr::ENUMERABLE != 0)
                    .map(|(key, value, _)| (key.to_string(), value.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn array_has_own_property(&self, array_id: usize, key: &str) -> bool {
        if key == "length" {
            return true;
        }
        if let Some(elements) = self.arrays.get(array_id)
            && let Ok(index) = key.parse::<usize>()
            && index < MAX_ARRAY_LENGTH
        {
            return index < elements.len() && !self.array_is_hole(array_id, index);
        }
        self.array_props
            .get(&array_id)
            .map(|properties| properties.contains_key(key))
            .unwrap_or(false)
    }

    /// The attributes of an own element, `None` when there is none.
    pub fn array_element_attrs(&self, array_id: usize, index: usize) -> Option<u8> {
        if index >= MAX_ARRAY_LENGTH {
            return self.array_named_attrs(array_id, &index.to_string());
        }
        if !self.array_has_own_property(array_id, &index.to_string()) {
            return None;
        }
        Some(self.array_attrs.get(&array_id).and_then(|attrs| attrs.elements.get(&index).copied()).unwrap_or(super::property_map::attr::DEFAULT))
    }

    pub fn array_element_enumerable(&self, array_id: usize, index: usize) -> bool {
        self.array_attrs.is_empty()
            || self.array_attrs.get(&array_id).and_then(|attrs| attrs.elements.get(&index)).is_none_or(|flags| flags & super::property_map::attr::ENUMERABLE != 0)
    }

    pub fn array_key_enumerable(&self, array_id: usize, key: &str) -> bool {
        match key.parse::<usize>() {
            Ok(index) if index < MAX_ARRAY_LENGTH => self.array_element_enumerable(array_id, index),
            _ => self.array_named_attrs(array_id, key).is_none_or(|flags| flags & super::property_map::attr::ENUMERABLE != 0),
        }
    }

    pub fn array_extensible(&self, array_id: usize) -> bool {
        self.array_attrs.get(&array_id).is_none_or(|attrs| attrs.extensible)
    }

    pub fn array_length_writable(&self, array_id: usize) -> bool {
        self.array_attrs.get(&array_id).is_none_or(|attrs| attrs.length_writable)
    }

    pub(crate) fn array_attrs_mut(&mut self, array_id: usize) -> &mut ArrayAttrs {
        self.arrays_restricted = 1;
        self.array_attrs.entry(array_id).or_default()
    }

    /// Stores an element with exact attributes, writing its value. Used by
    /// `defineProperty`, which has checked the change already.
    pub(crate) fn define_array_element(&mut self, array_id: usize, index: usize, value: Value, attrs: u8) {
        self.write_array_index(array_id, index, value);
        let default = super::property_map::attr::DEFAULT;
        if self.array_has_accessors(array_id) {
            self.forget_array_accessor(array_id, index);
        }
        if attrs == default {
            if let Some(entry) = self.array_attrs.get_mut(&array_id) {
                entry.elements.remove(&index);
            }
        } else {
            self.array_attrs_mut(array_id).elements.insert(index, attrs);
        }
    }

    /// Sets the length after a checked `defineProperty`; returns the length
    /// reached, which is above `requested` when a non-configurable element blocks a shrink.
    pub(crate) fn define_array_length(&mut self, array_id: usize, requested: usize) -> usize {
        let next = self.array_truncation_floor(array_id, requested);
        self.resize_array(array_id, next);
        next
    }

    /// The attributes of a named (non-index) own property of an array.
    pub fn array_named_attrs(&self, array_id: usize, key: &str) -> Option<u8> {
        self.array_props.get(&array_id)?.attrs(key)
    }

    /// Stores a named own property of an array with exact attributes.
    pub(crate) fn define_array_named(&mut self, array_id: usize, key: &str, value: Value, attrs: u8) {
        self.touch_prop_key(key);
        self.forget_array_named_accessor(array_id, key);
        if array_id < self.arrays.len() {
            self.array_props.entry(array_id).or_default().insert_with_attrs(key, value, attrs);
            if let Some(index) = Self::far_index(key) {
                self.note_far_index(array_id, index);
            }
        }
    }

    /// Makes an array's `length` read-only (`false`) or writable again.
    pub(crate) fn set_array_length_writable(&mut self, array_id: usize, writable: bool) {
        self.array_attrs_mut(array_id).length_writable = writable;
    }

    /// Stops an array taking new elements or properties.
    pub fn array_prevent_extensions(&mut self, array_id: usize) {
        self.array_attrs_mut(array_id).extensible = false;
    }

    /// `Object.seal` (`frozen` false) or `Object.freeze` on an array.
    pub fn array_seal(&mut self, array_id: usize, frozen: bool) {
        let length = self.array_len(array_id);
        let present: Vec<usize> = (0..length).filter(|index| !self.array_is_hole(array_id, *index)).collect();
        let default = super::property_map::attr::DEFAULT;
        let entry = self.array_attrs_mut(array_id);
        for index in present {
            let current = entry.elements.get(&index).copied().unwrap_or(default);
            let mut next = current & !super::property_map::attr::CONFIGURABLE;
            if frozen {
                next &= !super::property_map::attr::WRITABLE;
            }
            entry.elements.insert(index, next);
        }
        entry.extensible = false;
        if frozen {
            entry.length_writable = false;
        }
        if let Some(properties) = self.array_props.get_mut(&array_id) {
            properties.update_attrs(|_, attrs| {
                let attrs = attrs & !super::property_map::attr::CONFIGURABLE;
                if frozen { attrs & !super::property_map::attr::WRITABLE } else { attrs }
            });
        }
    }

    /// `Object.isSealed` (`frozen` false) or `Object.isFrozen` on an array.
    pub fn array_is_sealed(&self, array_id: usize, frozen: bool) -> bool {
        use super::property_map::attr;
        if self.array_extensible(array_id) || (frozen && self.array_length_writable(array_id)) {
            return false;
        }
        let length = self.array_len(array_id);
        let elements_closed = (0..length).filter(|index| !self.array_is_hole(array_id, *index)).all(|index| {
            self.array_element_attrs(array_id, index).is_some_and(|flags| flags & attr::CONFIGURABLE == 0 && (!frozen || flags & attr::WRITABLE == 0))
        });
        elements_closed
            && self.array_props.get(&array_id).is_none_or(|properties| {
                properties.iter_with_attrs().all(|(_, _, flags)| flags & attr::CONFIGURABLE == 0 && (!frozen || flags & attr::WRITABLE == 0))
            })
    }

    pub fn array_elements(&self, array_id: usize) -> Option<&[Value]> {
        self.arrays
            .get(array_id)
            .map(|elements| elements.as_slice())
    }
}

#[cfg(test)]
mod tests {
    use crate::runtime::{Heap, Value};

    #[test]
    fn replacing_elements_returns_them_and_gives_room_back() {
        let mut heap = Heap::new();
        let array = heap.alloc_array();
        (0..1000).for_each(|n| heap.array_push(array, Value::Int(n)));
        assert_eq!(heap.array_replace(array, 1..3, &[Value::Null]), [Value::Int(1), Value::Int(2)]);
        assert_eq!(heap.array_elements(array).unwrap()[..3], [Value::Int(0), Value::Null, Value::Int(3)]);
        assert_eq!(heap.array_replace(array, 2..999, &[]).len(), 997);
        assert!(heap.arrays.get(array).unwrap().capacity() < 64);
    }

    #[test]
    fn a_one_element_array_keeps_no_large_spare_room() {
        let mut heap = Heap::new();
        let array = heap.alloc_array();
        heap.array_push(array, Value::Int(1));
        assert!(heap.arrays[array].capacity() <= 16);
    }

    #[test]
    fn a_non_enumerable_element_is_not_enumerable() {
        let mut heap = Heap::new();
        let array = heap.alloc_array();
        heap.array_push(array, Value::Int(1));
        heap.array_push(array, Value::Int(2));
        heap.define_array_element(array, 1, Value::Int(2), super::super::property_map::attr::WRITABLE);
        assert!(heap.array_element_enumerable(array, 0));
        assert!(!heap.array_element_enumerable(array, 1));
        assert!(!heap.array_key_enumerable(array, "1"));
    }

    #[test]
    fn an_accessor_element_is_recorded_and_dropped_by_a_data_definition() {
        let mut heap = Heap::new();
        let array = heap.alloc_array();
        heap.array_push(array, Value::Int(1));
        assert!(!heap.array_has_accessors(array));
        heap.define_array_accessor(array, 0, Value::Int(7), Value::Undefined, super::super::property_map::attr::CONFIGURABLE);
        assert!(heap.array_has_accessors(array));
        assert_eq!(heap.array_accessor(array, 0), Some((Value::Int(7), Value::Undefined)));
        assert!(heap.element(&Value::Array(array), &Value::Int(0)).is_none());
        heap.define_array_element(array, 0, Value::Int(2), super::super::property_map::attr::DEFAULT);
        assert!(heap.array_accessor(array, 0).is_none());
        assert_eq!(heap.element(&Value::Array(array), &Value::Int(0)), Some(Value::Int(2)));
    }

    #[test]
    fn shrinking_an_array_drops_the_accessors_past_the_end() {
        let mut heap = Heap::new();
        let array = heap.alloc_array();
        heap.array_push(array, Value::Int(1));
        heap.array_push(array, Value::Int(2));
        heap.define_array_accessor(array, 1, Value::Int(7), Value::Undefined, super::super::property_map::attr::CONFIGURABLE);
        heap.set_array_prop(array, "length", Value::Int(1));
        assert!(!heap.array_has_accessors(array));
    }
}
