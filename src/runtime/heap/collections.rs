//! Storage for `Map`, `Set`, `WeakMap` and `WeakSet`, plus dates.
//!
//! Keys compare with SameValueZero: objects by identity, `NaN` equal to
//! itself, `+0` and `-0` alike. Entries stay in insertion order; a deleted
//! entry leaves a hole so iterators keep their place, and iteration skips
//! holes, which gives the spec's live iteration (entries added during a
//! loop are visited, deleted ones are not).

use super::Heap;
use crate::fast_hash::FastHasher;
use crate::runtime::Value;
use std::hash::{Hash, Hasher};

/// Whether the value can be held weakly (objects and unregistered symbols).
pub fn can_be_held_weakly(value: &Value) -> bool {
    !matches!(
        value,
        Value::Undefined | Value::Null | Value::Bool(_) | Value::Int(_) | Value::Number(_) | Value::BigInt(_) | Value::String(_)
    )
}

/// The bits of a number, `-0` folded into `+0` and every `NaN` into one.
fn number_bits(value: &Value) -> Option<u64> {
    let number = match value {
        Value::Int(n) => f64::from(*n),
        Value::Number(n) => *n,
        _ => return None,
    };
    Some(if number.is_nan() { f64::NAN.to_bits() } else { (number + 0.0).to_bits() })
}

/// SameValueZero.
#[inline]
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Int(a), Value::Int(b)) => a == b,
        (Value::Int(_) | Value::Number(_), _) => number_bits(a) == number_bits(b),
        (_, Value::Int(_) | Value::Number(_)) => false,
        _ => a == b,
    }
}

fn hash_of(value: &Value) -> usize {
    let mut hasher = FastHasher::default();
    match value {
        Value::Int(_) | Value::Number(_) => hasher.write_u64(number_bits(value).unwrap_or(0)),
        Value::String(text) | Value::BigInt(text) => hasher.write(text.as_bytes()),
        Value::Symbol(id)
        | Value::Object(id)
        | Value::Array(id)
        | Value::Map(id)
        | Value::Set(id)
        | Value::Date(id)
        | Value::Function(id)
        | Value::DynamicFunction(id)
        | Value::Generator(id)
        | Value::Promise(id)
        | Value::Cell(id) => {
            std::mem::discriminant(value).hash(&mut hasher);
            hasher.write_usize(*id);
        }
        // Few of these are keys: they meet in one place.
        Value::Undefined | Value::Uninit | Value::Null | Value::Bool(_) | Value::Builtin(_) | Value::BoundBuiltin(..) | Value::BoundFunction(_) => {
            std::mem::discriminant(value).hash(&mut hasher)
        }
    }
    hasher.finish() as usize
}

/// A slot no entry was put in.
const EMPTY: u32 = 0;
/// A slot whose entry was deleted: a search goes on past it.
const DELETED: u32 = u32::MAX;
/// Tables of up to this many entries are searched one by one.
const SEARCHED: usize = 8;

/// One collection's entries.
#[derive(Debug, Default)]
pub struct Table {
    entries: Vec<Option<(Value, Value)>>,
    /// Where keys are among the entries, plus one, by hash with the next slot tried after a
    /// taken one. Empty while the table is small.
    slots: Box<[u32]>,
    /// How many slots are not `EMPTY`.
    taken: usize,
    live: usize,
    /// Set for `WeakMap` / `WeakSet`.
    pub weak: bool,
}

impl Table {
    /// Where `key` is among the entries, and its slot if it has one.
    #[inline]
    fn find(&self, key: &Value) -> Option<(usize, Option<usize>)> {
        let is_at = |at: usize| matches!(self.entries.get(at), Some(Some((known, _))) if same(known, key));
        if self.slots.is_empty() {
            return (0..self.entries.len()).find(|at| is_at(*at)).map(|at| (at, None));
        }
        let mask = self.slots.len() - 1;
        let mut slot = hash_of(key) & mask;
        loop {
            match self.slots[slot] {
                EMPTY => return None,
                DELETED => {}
                at if is_at(at as usize - 1) => return Some((at as usize - 1, Some(slot))),
                _ => {}
            }
            slot = (slot + 1) & mask;
        }
    }

    /// Notes the place of an entry that has no slot yet.
    fn note(&mut self, at: usize) {
        let Some(Some((key, _))) = self.entries.get(at) else { return };
        let mask = self.slots.len() - 1;
        let mut slot = hash_of(key) & mask;
        while self.slots[slot] != EMPTY {
            slot = (slot + 1) & mask;
        }
        // Entries take 32 bytes each: memory ends long before their number leaves 32 bits.
        self.slots[slot] = at as u32 + 1;
        self.taken += 1;
    }

    /// Makes the slots anew, with room for as many entries again.
    fn index(&mut self) {
        self.taken = 0;
        if self.entries.len() <= SEARCHED {
            self.slots = Box::default();
            return;
        }
        self.slots = vec![EMPTY; (self.live.max(SEARCHED) * 2).next_power_of_two()].into_boxed_slice();
        (0..self.entries.len()).for_each(|at| self.note(at));
    }

    pub fn get(&self, key: &Value) -> Option<&Value> {
        let (at, _) = self.find(key)?;
        self.entries[at].as_ref().map(|(_, v)| v)
    }

    pub fn has(&self, key: &Value) -> bool {
        self.find(key).is_some()
    }

    pub fn set(&mut self, key: Value, value: Value) {
        if let Some((at, _)) = self.find(&key) {
            if let Some(entry) = &mut self.entries[at] {
                entry.1 = value;
            }
            return;
        }
        let key = match key {
            Value::Number(n) if n == 0.0 => Value::Int(0),
            other => other,
        };
        self.entries.push(Some((key, value)));
        self.live += 1;
        if self.slots.is_empty() && self.entries.len() <= SEARCHED {
            return;
        }
        // At least a quarter stays empty, so searches end.
        if (self.taken + 1) * 4 > self.slots.len() * 3 {
            self.index();
        } else {
            self.note(self.entries.len() - 1);
        }
    }

    pub fn delete(&mut self, key: &Value) -> bool {
        let Some((at, slot)) = self.find(key) else { return false };
        self.entries[at] = None;
        self.live -= 1;
        if let Some(slot) = slot {
            self.slots[slot] = DELETED;
        }
        true
    }

    /// Empties the table. Iterators past the old entries simply finish.
    pub fn clear(&mut self) {
        for entry in &mut self.entries {
            *entry = None;
        }
        self.live = 0;
        self.index();
    }

    pub fn size(&self) -> usize {
        self.live
    }

    /// Drops the entries whose keys `keep` turns down.
    pub(super) fn retain(&mut self, keep: impl Fn(&Value) -> bool) {
        let before = self.live;
        for entry in &mut self.entries {
            if entry.as_ref().is_some_and(|(key, _)| !keep(key)) {
                *entry = None;
                self.live -= 1;
            }
        }
        if self.live != before {
            self.index();
        }
    }

    /// Closes the holes deleted entries left, when they are most of the table.
    /// No iterator may be walking it.
    pub(super) fn compact(&mut self) {
        if self.entries.len() < 2 * self.live + 8 {
            return;
        }
        self.entries.retain(Option::is_some);
        self.entries.shrink_to_fit();
        self.index();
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
    /// Whether `value` can be a weak key: an object or a symbol `Symbol.for` did not make.
    pub fn can_hold_weakly(&self, value: &Value) -> bool {
        can_be_held_weakly(value) && !matches!(value, Value::Symbol(id) if self.symbol_key_for(*id).is_some())
    }

    pub fn alloc_map(&mut self) -> usize {
        self.charge(Self::OBJECT_BYTES);
        let id = super::place(&mut self.maps, &mut self.free.maps, Table::default());
        self.note_home(1, id);
        id
    }

    pub fn alloc_set(&mut self) -> usize {
        self.charge(Self::OBJECT_BYTES);
        let id = super::place(&mut self.sets, &mut self.free.sets, Table::default());
        self.note_home(2, id);
        id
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
        let id = super::place(&mut self.dates, &mut self.free.dates, timestamp_ms);
        self.note_home(3, id);
        id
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_find_what_they_hold_and_nothing_else() {
        let mut table = Table::default();
        let key = |n: i32| if n % 3 == 0 { Value::String(format!("k{n}").as_str().into()) } else { Value::Int(n) };
        for round in 0..3 {
            for n in 0..500 {
                table.set(key(n), Value::Int(n + round));
            }
            for n in (0..500).step_by(2) {
                assert!(table.delete(&key(n)));
                assert!(!table.delete(&key(n)));
            }
            assert_eq!(table.size(), 250);
            assert!((0..500).all(|n| table.get(&key(n)) == (n % 2 == 1).then_some(&Value::Int(n + round))));
            table.compact();
            assert_eq!(table.iter().count(), 250);
        }
        table.retain(|key| matches!(key, Value::Int(_)));
        assert!(!table.has(&key(3)) && table.has(&key(5)));
        table.clear();
        assert!(table.size() == 0 && !table.has(&key(5)));
    }

    #[test]
    fn numbers_are_keys_by_value() {
        let mut table = Table::default();
        table.set(Value::Number(-0.0), Value::Int(1));
        table.set(Value::Number(f64::NAN), Value::Int(2));
        table.set(Value::Int(7), Value::Int(3));
        table.set(Value::Object(7), Value::Int(4));
        let get = |key: Value| table.get(&key).cloned();
        assert_eq!(get(Value::Int(0)), Some(Value::Int(1)));
        assert_eq!(get(Value::Number(-f64::NAN)), Some(Value::Int(2)));
        assert_eq!(get(Value::Number(7.0)), Some(Value::Int(3)));
        assert_eq!(get(Value::Object(7)), Some(Value::Int(4)));
        assert_eq!(get(Value::Array(7)), None);
    }
}
