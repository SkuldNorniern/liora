//! An object's own properties, in the order the spec enumerates them:
//! array indices ascending, then other keys in insertion order. Small
//! objects (most of them) are a plain vector searched linearly; past
//! [`INDEXED_FROM`] entries a hash index is kept as well.

use crate::runtime::Value;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

const INDEXED_FROM: usize = 12;

/// Property attributes, as bits.
pub mod attr {
    pub const WRITABLE: u8 = 1;
    pub const ENUMERABLE: u8 = 2;
    pub const CONFIGURABLE: u8 = 4;
    /// What assignment creates: writable, enumerable and configurable.
    pub const DEFAULT: u8 = WRITABLE | ENUMERABLE | CONFIGURABLE;
    /// Built-in methods and `constructor`: writable and configurable.
    pub const HIDDEN: u8 = WRITABLE | CONFIGURABLE;
}

#[derive(Clone, Debug, Default)]
pub struct PropertyMap {
    entries: Vec<(String, Value, u8)>,
    index: Option<HashMap<String, usize, BuildHasherDefault<KeyHasher>>>,
}

/// Hashes a property name: short keys, looked up constantly.
#[derive(Clone, Debug, Default)]
struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.0 = (self.0.rotate_left(5) ^ u64::from_le_bytes(word)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }

    fn write_u8(&mut self, _: u8) {}

    fn finish(&self) -> u64 {
        // The table takes its bucket from the low bits, where a product mixes least.
        self.0 ^ (self.0 >> 32)
    }
}

fn array_index(key: &str) -> Option<u32> {
    let first = key.as_bytes().first()?;
    if !first.is_ascii_digit() || key.len() > 1 && *first == b'0' {
        return None;
    }
    key.parse::<u32>().ok().filter(|n| *n != u32::MAX)
}

impl PropertyMap {
    pub fn new() -> Self {
        Self::default()
    }

    fn position(&self, key: &str) -> Option<usize> {
        match &self.index {
            Some(index) => index.get(key).copied(),
            None => self.entries.iter().position(|(k, _, _)| k == key),
        }
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.position(key).map(|i| &self.entries[i].1)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        self.position(key).map(|i| &mut self.entries[i].1)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.position(key).is_some()
    }

    /// Sets `key`, keeping its place and attributes when it already exists;
    /// a new key gets the default attributes.
    pub fn insert(&mut self, key: String, value: Value) -> Option<Value> {
        if let Some(i) = self.position(&key) {
            return Some(std::mem::replace(&mut self.entries[i].1, value));
        }
        self.push(key, value, attr::DEFAULT);
        None
    }

    /// Sets `key` with `attrs`, keeping its place when it already exists.
    pub fn insert_with_attrs(&mut self, key: String, value: Value, attrs: u8) {
        if let Some(i) = self.position(&key) {
            self.entries[i].1 = value;
            self.entries[i].2 = attrs;
            return;
        }
        self.push(key, value, attrs);
    }

    fn push(&mut self, key: String, value: Value, attrs: u8) {
        if let Some(index) = &mut self.index {
            index.insert(key.clone(), self.entries.len());
        }
        self.entries.push((key, value, attrs));
        if self.index.is_none() && self.entries.len() > INDEXED_FROM {
            self.index = Some(self.entries.iter().enumerate().map(|(i, (k, _, _))| (k.clone(), i)).collect());
        }
    }

    pub fn attrs(&self, key: &str) -> Option<u8> {
        self.position(key).map(|i| self.entries[i].2)
    }

    pub fn set_attrs(&mut self, key: &str, attrs: u8) -> bool {
        match self.position(key) {
            Some(i) => {
                self.entries[i].2 = attrs;
                true
            }
            None => false,
        }
    }

    pub fn remove(&mut self, key: &str) -> Option<Value> {
        let i = self.position(key)?;
        let (_, value, _) = self.entries.remove(i);
        if let Some(index) = &mut self.index {
            index.remove(key);
            for (k, _, _) in &self.entries[i..] {
                if let Some(slot) = index.get_mut(k) {
                    *slot -= 1;
                }
            }
        }
        Some(value)
    }

    /// Capacity of the entry table (bytes are not counted here; entries are).
    pub fn capacity_hint(&self) -> usize {
        self.entries.capacity()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Entry positions in enumeration order.
    fn order(&self) -> impl Iterator<Item = usize> + '_ {
        let mut indices: Vec<(u32, usize)> =
            self.entries.iter().enumerate().filter_map(|(i, (k, _, _))| array_index(k).map(|n| (n, i))).collect();
        indices.sort_unstable();
        let numeric = indices.into_iter().map(|(_, i)| i);
        let named = self.entries.iter().enumerate().filter(|(_, (k, _, _))| array_index(k).is_none()).map(|(i, _)| i);
        numeric.chain(named)
    }

    /// Entries in enumeration order.
    pub fn iter(&self) -> impl Iterator<Item = (&String, &Value)> {
        self.order().map(move |i| (&self.entries[i].0, &self.entries[i].1))
    }

    /// Entries with their attributes, in enumeration order.
    pub fn iter_with_attrs(&self) -> impl Iterator<Item = (&String, &Value, u8)> {
        self.order().map(move |i| (&self.entries[i].0, &self.entries[i].1, self.entries[i].2))
    }

    /// Changes every entry's attributes.
    pub fn update_attrs(&mut self, mut change: impl FnMut(&Value, u8) -> u8) {
        for entry in &mut self.entries {
            entry.2 = change(&entry.1, entry.2);
        }
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.iter().map(|(k, _)| k)
    }

    pub fn values(&self) -> impl Iterator<Item = &Value> {
        self.entries.iter().map(|(_, v, _)| v)
    }
}

impl<'a> IntoIterator for &'a PropertyMap {
    type Item = (&'a String, &'a Value);
    type IntoIter = Box<dyn Iterator<Item = (&'a String, &'a Value)> + 'a>;

    fn into_iter(self) -> Self::IntoIter {
        Box::new(self.iter())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_follow_the_spec_order() {
        let mut map = PropertyMap::new();
        for key in ["b", "2", "a", "0", "10", "01"] {
            map.insert(key.to_string(), Value::Null);
        }
        let keys: Vec<&str> = map.keys().map(String::as_str).collect();
        assert_eq!(keys, ["0", "2", "10", "b", "a", "01"]);
    }

    #[test]
    fn large_maps_stay_consistent_through_removal() {
        let mut map = PropertyMap::new();
        for i in 0..40 {
            map.insert(format!("k{i}"), Value::Int(i));
        }
        assert_eq!(map.remove("k5"), Some(Value::Int(5)));
        map.insert("k1".to_string(), Value::Int(100));
        assert_eq!(map.get("k6"), Some(&Value::Int(6)));
        assert_eq!(map.get("k1"), Some(&Value::Int(100)));
        assert!(!map.contains_key("k5"));
        assert_eq!(map.keys().nth(1).map(String::as_str), Some("k1"));
        assert_eq!(map.len(), 39);
    }
}

/// An object's accessor properties (getter, setter) in definition order,
/// which is the order they enumerate in.
#[derive(Debug, Clone, Default)]
pub struct AccessorMap {
    /// Each key with how many data properties existed when it was defined.
    order: Vec<(String, usize)>,
    entries: std::collections::HashMap<String, (super::super::Value, super::super::Value)>,
}

impl AccessorMap {
    pub fn get(&self, key: &str) -> Option<&(super::super::Value, super::super::Value)> {
        self.entries.get(key)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    pub fn remove(&mut self, key: &str) -> Option<(super::super::Value, super::super::Value)> {
        let removed = self.entries.remove(key)?;
        self.order.retain(|(k, _)| k != key);
        Some(removed)
    }

    /// The accessor for `key`, made with no getter or setter if new.
    pub fn get_or_insert(&mut self, key: &str, position: usize) -> &mut (super::super::Value, super::super::Value) {
        if !self.entries.contains_key(key) {
            self.order.push((key.to_string(), position));
        }
        self.entries
            .entry(key.to_string())
            .or_insert((super::super::Value::Undefined, super::super::Value::Undefined))
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.order.iter().map(|(k, _)| k)
    }

    /// Each key with its data-property position, in definition order.
    pub fn positioned(&self) -> impl Iterator<Item = (&String, usize)> {
        self.order.iter().map(|(k, p)| (k, *p))
    }
}
