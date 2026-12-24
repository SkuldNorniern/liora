//! Storage for `Map`, `Set`, `WeakMap` and `WeakSet`, plus dates.
//!
//! Keys compare with SameValueZero: objects by identity, `NaN` equal to
//! itself, `+0` and `-0` alike. Entries stay in insertion order; a deleted
//! entry leaves a hole so iterators keep their place, and iteration skips
//! holes, which gives the spec's live iteration (entries added during a
//! loop are visited, deleted ones are not).

use super::Heap;
use crate::runtime::Value;
use crate::fast_hash::HashMap;

/// A value as a collection key: equal exactly when SameValueZero says so.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CollectionKey {
    Undefined,
    Null,
    Bool(bool),
    /// The bits of the number, `-0` folded into `+0` and every `NaN` into one.
    Number(u64),
    BigInt(String),
    String(String),
    Symbol(usize),
    Object(usize),
    Array(usize),
    Map(usize),
    Set(usize),
    Date(usize),
    Function(usize),
    DynamicFunction(usize),
    Builtin(u16),
    Generator(usize),
    Promise(usize),
    /// Bound functions have no identity of their own here; keyed by shape.
    Other(String),
}

impl CollectionKey {
    pub fn of(value: &Value) -> Self {
        let number = |n: f64| {
            let n = if n == 0.0 { 0.0 } else { n };
            Self::Number(if n.is_nan() { f64::NAN.to_bits() } else { n.to_bits() })
        };
        match value {
            Value::Undefined => Self::Undefined,
            Value::Null => Self::Null,
            Value::Bool(b) => Self::Bool(*b),
            Value::Int(n) => number(f64::from(*n)),
            Value::Number(n) => number(*n),
            Value::BigInt(text) => Self::BigInt(text.to_string()),
            Value::String(text) => Self::String(text.clone().into()),
            Value::Symbol(id) => Self::Symbol(*id),
            Value::Object(id) => Self::Object(*id),
            Value::Array(id) => Self::Array(*id),
            Value::Map(id) => Self::Map(*id),
            Value::Set(id) => Self::Set(*id),
            Value::Date(id) => Self::Date(*id),
            Value::Function(id) => Self::Function(*id),
            Value::DynamicFunction(id) => Self::DynamicFunction(*id),
            Value::Builtin(id) => Self::Builtin(*id),
            Value::Generator(id) => Self::Generator(*id),
            Value::Promise(id) => Self::Promise(*id),
            other => Self::Other(format!("{other:?}")),
        }
    }

    /// Whether the value can be held weakly (objects and unregistered symbols).
    pub fn can_be_held_weakly(value: &Value) -> bool {
        !matches!(
            value,
            Value::Undefined | Value::Null | Value::Bool(_) | Value::Int(_) | Value::Number(_) | Value::BigInt(_) | Value::String(_)
        )
    }
}

/// One collection's entries.
#[derive(Debug, Default)]
pub struct Table {
    entries: Vec<Option<(Value, Value)>>,
    pub(super) index: HashMap<CollectionKey, usize>,
    /// Set for `WeakMap` / `WeakSet`.
    pub weak: bool,
}

impl Table {
    pub fn get(&self, key: &Value) -> Option<&Value> {
        let at = *self.index.get(&CollectionKey::of(key))?;
        self.entries[at].as_ref().map(|(_, v)| v)
    }

    pub fn has(&self, key: &Value) -> bool {
        self.index.contains_key(&CollectionKey::of(key))
    }

    pub fn set(&mut self, key: Value, value: Value) {
        let normalized = match key {
            Value::Number(n) if n == 0.0 => Value::Int(0),
            other => other,
        };
        let id = CollectionKey::of(&normalized);
        if let Some(&at) = self.index.get(&id) {
            if let Some(entry) = &mut self.entries[at] {
                entry.1 = value;
            }
            return;
        }
        self.index.insert(id, self.entries.len());
        self.entries.push(Some((normalized, value)));
    }

    pub fn delete(&mut self, key: &Value) -> bool {
        match self.index.remove(&CollectionKey::of(key)) {
            Some(at) => {
                self.entries[at] = None;
                true
            }
            None => false,
        }
    }

    /// Empties the table. Iterators past the old entries simply finish.
    pub fn clear(&mut self) {
        for entry in &mut self.entries {
            *entry = None;
        }
        self.index.clear();
    }

    pub fn size(&self) -> usize {
        self.index.len()
    }

    /// Drops the entries whose keys `keep` turns down.
    pub(super) fn retain(&mut self, keep: impl Fn(&Value) -> bool) {
        for entry in &mut self.entries {
            if let Some((key, _)) = entry
                && !keep(key)
            {
                self.index.remove(&CollectionKey::of(key));
                *entry = None;
            }
        }
    }

    /// Closes the holes deleted entries left, when they are most of the table.
    /// No iterator may be walking it.
    pub(super) fn compact(&mut self) {
        if self.entries.len() < 2 * self.index.len() + 8 {
            return;
        }
        self.entries.retain(Option::is_some);
        self.entries.shrink_to_fit();
        for (at, (key, _)) in self.entries.iter().flatten().enumerate() {
            self.index.insert(CollectionKey::of(key), at);
        }
    }

    /// The first live entry at or after `position`, with its position.
    pub fn next_from(&self, position: usize) -> Option<(usize, &Value, &Value)> {
        self.entries.iter().enumerate().skip(position).find_map(|(i, entry)| entry.as_ref().map(|(k, v)| (i, k, v)))
    }

    /// Live entries in order.
    pub fn iter(&self) -> impl Iterator<Item = (&Value, &Value)> {
        self.entries.iter().filter_map(|entry| entry.as_ref().map(|(k, v)| (k, v)))
    }
}

impl Heap {
    pub fn alloc_map(&mut self) -> usize {
        self.charge(Self::OBJECT_BYTES);
        super::place(&mut self.maps, &mut self.free.maps, Table::default())
    }

    pub fn alloc_set(&mut self) -> usize {
        self.charge(Self::OBJECT_BYTES);
        super::place(&mut self.sets, &mut self.free.sets, Table::default())
    }

    pub fn map_table(&self, id: usize) -> Option<&Table> {
        self.maps.get(id)
    }

    pub fn map_table_mut(&mut self, id: usize) -> Option<&mut Table> {
        self.maps.get_mut(id)
    }

    pub fn set_table(&self, id: usize) -> Option<&Table> {
        self.sets.get(id)
    }

    pub fn set_table_mut(&mut self, id: usize) -> Option<&mut Table> {
        self.sets.get_mut(id)
    }

    pub fn map_set(&mut self, map_id: usize, key: Value, value: Value) {
        if let Some(table) = self.maps.get_mut(map_id) {
            table.set(key, value);
            self.charge(2 * Self::ELEMENT_BYTES);
        }
    }

    pub fn map_get(&self, map_id: usize, key: &Value) -> Value {
        self.maps.get(map_id).and_then(|t| t.get(key).cloned()).unwrap_or(Value::Undefined)
    }

    pub fn map_has(&self, map_id: usize, key: &Value) -> bool {
        self.maps.get(map_id).is_some_and(|t| t.has(key))
    }

    pub fn map_size(&self, map_id: usize) -> usize {
        self.maps.get(map_id).map(Table::size).unwrap_or(0)
    }

    pub fn set_add(&mut self, set_id: usize, value: Value) {
        if let Some(table) = self.sets.get_mut(set_id) {
            table.set(value, Value::Undefined);
            self.charge(2 * Self::ELEMENT_BYTES);
        }
    }

    pub fn set_has(&self, set_id: usize, value: &Value) -> bool {
        self.sets.get(set_id).is_some_and(|t| t.has(value))
    }

    pub fn set_size(&self, set_id: usize) -> usize {
        self.sets.get(set_id).map(Table::size).unwrap_or(0)
    }

    /// The set's values in order.
    pub fn set_values(&self, set_id: usize) -> Vec<Value> {
        self.sets.get(set_id).map(|t| t.iter().map(|(k, _)| k.clone()).collect()).unwrap_or_default()
    }

    pub fn alloc_date(&mut self, timestamp_ms: f64) -> usize {
        super::place(&mut self.dates, &mut self.free.dates, timestamp_ms)
    }

    pub fn date_timestamp(&self, date_id: usize) -> f64 {
        self.dates.get(date_id).copied().unwrap_or(0.0)
    }

    pub fn set_date_timestamp(&mut self, date_id: usize, milliseconds: f64) {
        if let Some(date_slot) = self.dates.get_mut(date_id) {
            *date_slot = milliseconds;
        }
    }
}
