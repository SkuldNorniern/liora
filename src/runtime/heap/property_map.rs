//! An object's own properties, in the order the spec enumerates them:
//! array indices ascending, then other keys in insertion order.
//!
//! Objects given the same keys in the same order share one [`KeyTable`]; each keeps only its
//! values. A table grows at its end while objects agree on the next key and branches where they
//! do not. An object that removes or changes a key, has array indices other than 0, 1, 2... at its
//! start or grows past [`SHARED_MAX`] keeps its keys to itself.

use crate::fast_hash::{FastHasher, HashMap};
use crate::runtime::Value;
use std::cell::{Cell, OnceCell, RefCell};
use std::hash::Hasher;
use std::rc::Rc;

const FIRST_BLOCK: usize = 4;
const BLOCKS: usize = 4;
/// Blocks of 4, 8, 16 and 32 keys.
const SHARED_MAX: usize = FIRST_BLOCK * ((1 << BLOCKS) - 1);
/// Tables with more keys than this are searched by hash.
const INDEXED_FROM: usize = 8;
const PROBES: usize = 128;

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

fn hash_of(key: &str) -> u32 {
    let mut hasher = FastHasher::default();
    hasher.write(key.as_bytes());
    let hash = hasher.finish();
    (hash ^ (hash >> 32)) as u32
}

pub(crate) fn array_index(key: &str) -> Option<u32> {
    let first = key.as_bytes().first()?;
    if !first.is_ascii_digit() || key.len() > 1 && *first == b'0' {
        return None;
    }
    key.parse::<u32>().ok().filter(|n| *n != u32::MAX)
}

#[derive(Clone, Debug)]
struct Entry {
    key: Rc<str>,
    hash: u32,
    attrs: u8,
}

impl Entry {
    #[inline(always)]
    fn is(&self, key: &str, hash: u32) -> bool {
        self.hash == hash && *self.key == *key
    }
}

/// Keys shared by objects; an object with `n` values has the first `n`. Entries never change
/// once written, so a position found stays right.
#[derive(Debug)]
#[repr(C)]
struct KeyTable {
    id: u64,
    len: Cell<usize>,
    blocks: [OnceCell<Box<[OnceCell<Entry>]>>; BLOCKS],
    /// Positions plus one, by key hash.
    probes: OnceCell<Box<[Cell<u8>; PROBES]>>,
    /// Tables that go on differently after some of these keys, by [`branch_id`].
    branches: RefCell<HashMap<u64, Rc<KeyTable>>>,
}

/// Where position `i` is: its block and its place there.
#[inline(always)]
fn place(i: usize) -> (usize, usize) {
    let block = ((i / FIRST_BLOCK + 1).ilog2()) as usize;
    (block, i - FIRST_BLOCK * ((1 << block) - 1))
}

fn branch_id(at: usize, hash: u32, attrs: u8) -> u64 {
    u64::from(hash) << 16 | (at as u64) << 8 | u64::from(attrs)
}

thread_local! {
    /// Whether some object was ever given `Symbol.hasInstance`.
    static HAS_INSTANCE: Cell<bool> = const { Cell::new(false) };
    static NEXT_ID: Cell<u64> = const { Cell::new(1) };
    /// The table without keys; every other table is reached through its branches.
    static ROOT: KeyTable = KeyTable::new();
}

impl KeyTable {
    fn new() -> Self {
        Self { id: fresh_id(), len: Cell::new(0), blocks: Default::default(), probes: OnceCell::new(), branches: RefCell::default() }
    }

    #[inline(always)]
    fn entry(&self, i: usize) -> &Entry {
        let (block, at) = place(i);
        self.blocks[block].get().and_then(|block| block[at].get()).expect("a key exists for every value")
    }

    #[inline]
    fn position(&self, key: &str, hash: u32) -> Option<usize> {
        let len = self.len.get();
        if len <= INDEXED_FROM {
            return (0..len).find(|&i| self.entry(i).is(key, hash));
        }
        let probes = self.probes.get()?;
        let mut at = hash as usize % PROBES;
        loop {
            match probes[at].get() {
                0 => return None,
                found if self.entry(usize::from(found) - 1).is(key, hash) => return Some(usize::from(found) - 1),
                _ => at = (at + 1) % PROBES,
            }
        }
    }

    fn append(&self, entry: Entry) {
        note_key(&entry.key);
        let i = self.len.get();
        let (block, at) = place(i);
        let hash = entry.hash;
        let slots = self.blocks[block].get_or_init(|| (0..FIRST_BLOCK << block).map(|_| OnceCell::new()).collect());
        let fresh = slots[at].set(entry).is_ok();
        debug_assert!(fresh, "a key is written once");
        self.len.set(i + 1);
        if i + 1 == INDEXED_FROM + 1 {
            let probes = self.probes.get_or_init(|| Box::new([const { Cell::new(0) }; PROBES]));
            (0..=i).for_each(|i| Self::index(probes, self.entry(i).hash, i));
        } else if let Some(probes) = self.probes.get() {
            Self::index(probes, hash, i);
        }
    }

    fn index(probes: &[Cell<u8>; PROBES], hash: u32, i: usize) {
        let mut at = hash as usize % PROBES;
        while probes[at].get() != 0 {
            at = (at + 1) % PROBES;
        }
        probes[at].set(i as u8 + 1);
    }

    /// The table holding this one's first `at` keys and then `key`.
    fn branch(&self, at: usize, key: &str, hash: u32, attrs: u8) -> Rc<KeyTable> {
        let make = || {
            let table = KeyTable::new();
            (0..at).for_each(|i| table.append(self.entry(i).clone()));
            table.append(Entry { key: Rc::from(key), hash, attrs });
            Rc::new(table)
        };
        let mut branches = self.branches.borrow_mut();
        let found = branches.entry(branch_id(at, hash, attrs)).or_insert_with(make);
        if found.entry(at).is(key, hash) { Rc::clone(found) } else { make() }
    }

    /// Drops branches no object uses; whether any is left.
    fn prune(&self) -> bool {
        let mut branches = self.branches.borrow_mut();
        branches.retain(|_, table| table.prune() || Rc::strong_count(table) > 1);
        if branches.capacity() > 64 && branches.len() * 4 < branches.capacity() {
            branches.shrink_to_fit();
        }
        !branches.is_empty()
    }
}

/// Notes a key that changes what an operator does.
fn note_key(key: &str) {
    if key == "Symbol.hasInstance" {
        HAS_INSTANCE.set(true);
    }
}

/// Forgets keys set while the built-ins were made: `Function.prototype[Symbol.hasInstance]` cannot be changed.
pub(crate) fn clear_has_instance() {
    HAS_INSTANCE.set(false);
}

/// Whether `instanceof` has to look for `Symbol.hasInstance`.
pub(crate) fn has_instance_used() -> bool {
    HAS_INSTANCE.get()
}

/// A number no key table or set of own keys had before; 0 stands for no keys.
fn fresh_id() -> u64 {
    NEXT_ID.with(|next| next.replace(next.get() + 1))
}

/// Lets go of key tables no object uses any more.
pub(crate) fn prune_key_tables() {
    ROOT.with(KeyTable::prune);
}

/// Keys of one object only.
#[derive(Clone, Debug, Default)]
#[repr(C)]
struct OwnKeys {
    /// As wide as the counts of an `Rc`: compiled code finds `id` where it is in shared keys.
    _counts: [usize; 2],
    /// Changes with every change of the keys or their attributes.
    id: u64,
    entries: Vec<Entry>,
    index: Option<HashMap<Rc<str>, usize>>,
}

impl OwnKeys {
    #[inline]
    fn position(&self, key: &str, hash: u32) -> Option<usize> {
        match &self.index {
            Some(index) => index.get(key).copied(),
            None => self.entries.iter().position(|entry| entry.is(key, hash)),
        }
    }

    fn push(&mut self, entry: Entry) {
        note_key(&entry.key);
        self.id = fresh_id();
        if let Some(index) = &mut self.index {
            index.insert(Rc::clone(&entry.key), self.entries.len());
        }
        self.entries.push(entry);
        if self.index.is_none() && self.entries.len() > INDEXED_FROM {
            self.index = Some(self.entries.iter().enumerate().map(|(i, entry)| (Rc::clone(&entry.key), i)).collect());
        }
    }

    fn remove(&mut self, i: usize) {
        self.id = fresh_id();
        let removed = self.entries.remove(i);
        if let Some(index) = &mut self.index {
            index.remove(&removed.key);
            for entry in &self.entries[i..] {
                if let Some(slot) = index.get_mut(&entry.key) {
                    *slot -= 1;
                }
            }
        }
    }
}

/// Laid out as a 64-bit number for the kind and the pointer after it.
#[derive(Clone, Debug, Default)]
#[repr(u64)]
enum Keys {
    #[default]
    None,
    Shared(Rc<KeyTable>),
    Own(Box<OwnKeys>),
}

#[derive(Clone, Debug, Default)]
pub struct PropertyMap {
    keys: Keys,
    values: Vec<Value>,
}

/// The number of [`Keys::Shared`].
pub(crate) const NO_KEYS: u64 = 0;

/// A key table held by what remembers it, so that it stays the one its objects share.
#[derive(Clone)]
pub(crate) struct SharedKeys(Rc<KeyTable>);

/// Which words of a vector are its pointer and its length.
pub(crate) fn vec_words<T>() -> (usize, usize) {
    let vec: std::mem::ManuallyDrop<Vec<T>> = std::mem::ManuallyDrop::new(Vec::new());
    const { assert!(size_of::<Vec<T>>() == 3 * size_of::<usize>()) };
    // SAFETY: a vector is three words, and an empty one of dangling address 8 or more only has
    // that address in the pointer's; the numbers stand for a length and a capacity never used.
    unsafe {
        let mut vec = vec;
        let words = (&raw mut *vec).cast::<usize>();
        let address = vec.as_ptr() as usize;
        let pointer = (0..3).find(|word| *words.add(*word) == address).expect("a vector has a pointer");
        let count = (0..3)
            .find(|word| {
                let old = words.add(*word).replace(1);
                let found = *word != pointer && vec.len() == 1;
                words.add(*word).write(old);
                found
            })
            .expect("a vector has a length");
        (pointer, count)
    }
}

/// Byte offsets in a [`PropertyMap`], and of the id from what the pointer to shared keys points at.
pub(crate) struct MapLayout {
    pub keys: usize,
    pub table: usize,
    pub table_id: usize,
    pub values: usize,
    pub count: usize,
}

impl MapLayout {
    pub(crate) fn probe() -> Self {
        let shared = Rc::new(KeyTable::new());
        // SAFETY: an `Rc` is one pointer.
        let pointer = unsafe { std::mem::transmute_copy::<Rc<KeyTable>, usize>(&shared) };
        let (keys, values) = (std::mem::offset_of!(PropertyMap, keys), std::mem::offset_of!(PropertyMap, values));
        let (first, count) = vec_words::<Value>();
        let table_id = Rc::as_ptr(&shared) as usize - pointer + std::mem::offset_of!(KeyTable, id);
        assert_eq!(table_id, std::mem::offset_of!(OwnKeys, id));
        Self {
            keys,
            table: keys + size_of::<u64>(),
            table_id,
            values: values + first * size_of::<usize>(),
            count: values + count * size_of::<usize>(),
        }
    }
}

impl PropertyMap {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline(always)]
    fn position(&self, key: &str) -> Option<usize> {
        match &self.keys {
            Keys::None => None,
            _ => self.position_hashed(key, hash_of(key)),
        }
    }

    #[inline(always)]
    fn position_hashed(&self, key: &str, hash: u32) -> Option<usize> {
        match &self.keys {
            Keys::None => None,
            Keys::Shared(table) => table.position(key, hash).filter(|&i| i < self.values.len()),
            Keys::Own(own) => own.position(key, hash),
        }
    }

    #[inline(always)]
    fn entry(&self, i: usize) -> &Entry {
        match &self.keys {
            Keys::Own(own) => &own.entries[i],
            Keys::Shared(table) => table.entry(i),
            Keys::None => unreachable!("an object without keys has no positions"),
        }
    }

    /// The keys as this object's alone, to change them.
    fn own(&mut self) -> &mut OwnKeys {
        if !matches!(self.keys, Keys::Own(_)) {
            let mut own = OwnKeys::default();
            (0..self.values.len()).for_each(|i| own.push(self.entry(i).clone()));
            self.keys = Keys::Own(Box::new(own));
        }
        match &mut self.keys {
            Keys::Own(own) => own,
            _ => unreachable!("made just above"),
        }
    }

    /// Names the keys: objects with equal ids have the same key at every position both have.
    #[inline(always)]
    pub(crate) fn keys_id(&self) -> u64 {
        match &self.keys {
            Keys::None => 0,
            Keys::Shared(table) => table.id,
            Keys::Own(own) => own.id,
        }
    }

    /// No properties, with room for the values of `count`.
    pub(crate) fn with_room(count: usize) -> Self {
        Self { keys: Keys::None, values: Vec::with_capacity(count) }
    }

    /// An object with this one's keys and `values`, one for each key.
    pub(crate) fn with_values(&self, values: Vec<Value>) -> Self {
        Self { keys: self.keys.clone(), values }
    }

    pub(crate) fn values_slice(&self) -> &[Value] {
        &self.values
    }

    /// Gives the object keys, and an id, of its own.
    pub(crate) fn keep_apart(&mut self) {
        self.own().id = fresh_id();
    }

    /// Whether objects with the same keys share their table.
    pub(crate) fn is_shared(&self) -> bool {
        matches!(self.keys, Keys::Shared(_))
    }

    pub(crate) fn shared_keys(&self) -> Option<SharedKeys> {
        match &self.keys {
            Keys::Shared(table) => Some(SharedKeys(Rc::clone(table))),
            _ => None,
        }
    }

    /// Adds the value of the key that `after` has next. This object's keys must be the first ones
    /// of `after`, all of them shared.
    #[inline(always)]
    pub(crate) fn append_known(&mut self, after: &SharedKeys, value: Value) {
        debug_assert!(!matches!(self.keys, Keys::Own(_)) && self.values.len() < after.0.len.get());
        if !matches!(&self.keys, Keys::Shared(table) if Rc::ptr_eq(table, &after.0)) {
            self.keys = Keys::Shared(Rc::clone(&after.0));
        }
        if self.values.capacity() == 0 {
            self.values.reserve_exact(2);
        }
        self.values.push(value);
    }

    /// The position and attributes of `key`.
    pub(crate) fn find(&self, key: &str) -> Option<(usize, u8)> {
        self.position(key).map(|i| (i, self.entry(i).attrs))
    }

    #[inline(always)]
    pub(crate) fn at(&self, i: usize) -> Option<&Value> {
        self.values.get(i)
    }

    #[inline(always)]
    pub(crate) fn at_mut(&mut self, i: usize) -> Option<&mut Value> {
        self.values.get_mut(i)
    }

    /// Adds a key the object does not have, as assignment does.
    #[inline]
    pub(crate) fn append(&mut self, key: &str, value: Value) {
        self.push(key, hash_of(key), value, attr::DEFAULT);
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.position(key).map(|i| &self.values[i])
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        self.position(key).map(|i| &mut self.values[i])
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.position(key).is_some()
    }

    /// Sets `key`, keeping its place and attributes when it already exists;
    /// a new key gets the default attributes.
    pub fn insert(&mut self, key: &str, value: Value) -> Option<Value> {
        let hash = hash_of(key);
        if let Some(i) = self.position_hashed(key, hash) {
            return Some(std::mem::replace(&mut self.values[i], value));
        }
        self.push(key, hash, value, attr::DEFAULT);
        None
    }

    /// Sets `key` with `attrs`, keeping its place when it already exists.
    pub fn insert_with_attrs(&mut self, key: &str, value: Value, attrs: u8) {
        let hash = hash_of(key);
        if let Some(i) = self.position_hashed(key, hash) {
            self.values[i] = value;
            self.set_attrs_at(i, attrs);
            return;
        }
        self.push(key, hash, value, attrs);
    }

    /// Whether every key so far is an array index, and `index` comes next.
    fn next_is_index(&self, at: usize, index: u32) -> bool {
        index as usize == at && (at == 0 || array_index(&self.entry(at - 1).key).is_some())
    }

    fn push(&mut self, key: &str, hash: u32, value: Value, attrs: u8) {
        let at = self.values.len();
        if !matches!(self.keys, Keys::Own(_)) && (at == SHARED_MAX || array_index(key).is_some_and(|index| !self.next_is_index(at, index))) {
            self.own();
        }
        match &mut self.keys {
            Keys::Own(own) => own.push(Entry { key: Rc::from(key), hash, attrs }),
            Keys::None => self.keys = Keys::Shared(ROOT.with(|root| root.branch(0, key, hash, attrs))),
            Keys::Shared(table) if table.len.get() == at => table.append(Entry { key: Rc::from(key), hash, attrs }),
            Keys::Shared(table) => {
                let next = table.entry(at);
                if !next.is(key, hash) || next.attrs != attrs {
                    *table = table.branch(at, key, hash, attrs);
                }
            }
        }
        if self.values.capacity() == 0 {
            self.values.reserve_exact(2);
        }
        self.values.push(value);
    }

    /// Gives back unused room.
    pub(super) fn fit(&mut self) {
        super::gc::fit(&mut self.values);
        if let Keys::Own(own) = &mut self.keys {
            super::gc::fit(&mut own.entries);
        }
    }

    /// Moves the keys that exist to the front, in the order given.
    pub fn promote(&mut self, keys: &[&str]) {
        let mut front: Vec<usize> = Vec::new();
        for key in keys {
            if let Some(i) = self.position(key) {
                front.push(i);
            }
        }
        if front.is_empty() {
            return;
        }
        let total = self.values.len();
        let order: Vec<usize> = front.iter().copied().chain((0..total).filter(|i| !front.contains(i))).collect();
        let entries: Vec<Entry> = order.iter().map(|&i| self.entry(i).clone()).collect();
        let mut values: Vec<Value> = order.iter().map(|&i| self.values[i].clone()).collect();
        std::mem::swap(&mut self.values, &mut values);
        let mut own = OwnKeys::default();
        for entry in entries {
            own.push(entry);
        }
        self.keys = Keys::Own(Box::new(own));
    }

    pub fn attrs(&self, key: &str) -> Option<u8> {
        self.position(key).map(|i| self.entry(i).attrs)
    }

    fn set_attrs_at(&mut self, i: usize, attrs: u8) {
        if self.entry(i).attrs != attrs {
            let own = self.own();
            own.entries[i].attrs = attrs;
            own.id = fresh_id();
        }
    }

    pub fn set_attrs(&mut self, key: &str, attrs: u8) -> bool {
        let found = self.position(key);
        if let Some(i) = found {
            self.set_attrs_at(i, attrs);
        }
        found.is_some()
    }

    pub(crate) fn index_of(&self, key: &str) -> Option<usize> {
        self.position(key)
    }

    pub(crate) fn insert_at(&mut self, at: usize, key: &str, value: Value, attrs: u8) {
        let at = at.min(self.values.len());
        if at == self.values.len() {
            self.push(key, hash_of(key), value, attrs);
            return;
        }
        let entry = Entry { key: Rc::from(key), hash: hash_of(key), attrs };
        note_key(key);
        let mut own = std::mem::take(self.own());
        own.entries.insert(at, entry);
        let mut rebuilt = OwnKeys::default();
        for entry in own.entries {
            rebuilt.push(entry);
        }
        self.keys = Keys::Own(Box::new(rebuilt));
        self.values.insert(at, value);
    }

    pub fn remove(&mut self, key: &str) -> Option<Value> {
        let i = self.position(key)?;
        // Without its last key an object still has the first ones of the same table.
        if matches!(self.keys, Keys::Own(_)) || i + 1 != self.values.len() {
            self.own().remove(i);
        }
        Some(self.values.remove(i))
    }

    /// Capacity of the value table (bytes are not counted here; entries are).
    pub fn capacity_hint(&self) -> usize {
        self.values.capacity()
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Entry positions in enumeration order.
    fn order(&self) -> impl Iterator<Item = usize> + '_ {
        // In a shared table array indices come first and in order.
        let mut indices: Vec<(u32, usize)> = match &self.keys {
            Keys::Own(own) => own.entries.iter().enumerate().filter_map(|(i, entry)| array_index(&entry.key).map(|n| (n, i))).collect(),
            _ => Vec::new(),
        };
        indices.sort_unstable();
        let mixed = !indices.is_empty();
        let named = (0..self.values.len()).filter(move |&i| !mixed || array_index(&self.entry(i).key).is_none());
        indices.into_iter().map(|(_, i)| i).chain(named)
    }

    /// Entries in enumeration order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.order().map(move |i| (&*self.entry(i).key, &self.values[i]))
    }

    /// Entries with their attributes, in enumeration order.
    pub fn iter_with_attrs(&self) -> impl Iterator<Item = (&str, &Value, u8)> {
        self.order().map(move |i| {
            let entry = self.entry(i);
            (&*entry.key, &self.values[i], entry.attrs)
        })
    }

    /// Changes every entry's attributes.
    pub fn update_attrs(&mut self, mut change: impl FnMut(&Value, u8) -> u8) {
        for i in 0..self.values.len() {
            let attrs = change(&self.values[i], self.entry(i).attrs);
            self.set_attrs_at(i, attrs);
        }
    }

    pub(crate) fn keys_by_creation(&self) -> impl Iterator<Item = &str> {
        (0..self.values.len()).map(move |i| &*self.entry(i).key)
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.order().map(move |i| &*self.entry(i).key)
    }

    pub fn values(&self) -> impl Iterator<Item = &Value> {
        self.values.iter()
    }

    pub(crate) fn values_mut(&mut self) -> impl Iterator<Item = &mut Value> {
        self.values.iter_mut()
    }
}

impl<'a> IntoIterator for &'a PropertyMap {
    type Item = (&'a str, &'a Value);
    type IntoIter = Box<dyn Iterator<Item = (&'a str, &'a Value)> + 'a>;

    fn into_iter(self) -> Self::IntoIter {
        Box::new(self.iter())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(keys: &[&str]) -> PropertyMap {
        let mut map = PropertyMap::new();
        for (i, key) in keys.iter().enumerate() {
            map.insert(key, Value::Int(i as i32));
        }
        map
    }

    fn table(map: &PropertyMap) -> &Rc<KeyTable> {
        match &map.keys {
            Keys::Shared(table) => table,
            other => panic!("not shared: {other:?}"),
        }
    }

    fn keys(map: &PropertyMap) -> Vec<&str> {
        map.keys().collect()
    }

    #[test]
    fn keys_follow_the_spec_order() {
        assert_eq!(keys(&with(&["b", "2", "a", "0", "10", "01"])), ["0", "2", "10", "b", "a", "01"]);
    }

    #[test]
    fn a_key_inserted_in_the_middle_keeps_the_rest_in_order() {
        let mut map = with(&["a", "b", "c"]);
        map.insert_at(1, "x", Value::Int(9), attr::DEFAULT);
        assert_eq!(keys(&map), ["a", "x", "b", "c"]);
        assert_eq!(map.get("b"), Some(&Value::Int(1)));
        assert_eq!(map.index_of("c"), Some(3));
    }

    #[test]
    fn accessor_positions_follow_data_removal_and_conversion() {
        let mut accessors = AccessorMap::default();
        accessors.get_or_insert("p", 1);
        accessors.get_or_insert("q", 3);
        accessors.data_removed_at(0);
        assert_eq!(accessors.positioned().map(|(_, p)| p).collect::<Vec<_>>(), [0, 2]);
        assert_eq!(accessors.take_for_data("p"), Some(0));
        assert_eq!(accessors.positioned().map(|(_, p)| p).collect::<Vec<_>>(), [3]);
    }

    #[test]
    fn large_maps_stay_consistent_through_removal() {
        for count in [9, 40, 60, 61, 200] {
            let mut map = PropertyMap::new();
            for i in 0..count {
                map.insert(&format!("k{i}"), Value::Int(i));
            }
            assert_eq!(map.remove("k5"), Some(Value::Int(5)));
            map.insert("k1", Value::Int(100));
            assert_eq!(map.get("k6"), Some(&Value::Int(6)));
            assert_eq!(map.get("k1"), Some(&Value::Int(100)));
            assert!(!map.contains_key("k5"));
            assert_eq!(map.keys().nth(1), Some("k1"));
            assert_eq!(map.keys().nth(5), Some("k6"));
            assert_eq!(map.len(), count as usize - 1);
        }
    }

    #[test]
    fn leading_indices_are_shared_and_others_are_not() {
        let list = with(&["0", "1", "length"]);
        assert!(Rc::ptr_eq(table(&list), table(&with(&["0", "1", "length"]))));
        let mut late = with(&["0", "a"]);
        late.insert("1", Value::Null);
        assert_eq!((late.is_shared(), keys(&late)), (false, vec!["0", "1", "a"]));
        assert_eq!(keys(&with(&["1", "0"])), ["0", "1"]);
    }

    #[test]
    fn equal_objects_share_their_keys() {
        let (a, b) = (with(&["x", "y", "z"]), with(&["x", "y"]));
        assert!(Rc::ptr_eq(table(&a), table(&b)));
        // The longer object's key is not the shorter one's.
        assert!(b.get("z").is_none() && !b.contains_key("z"));
        assert_eq!(keys(&b), ["x", "y"]);
    }

    #[test]
    fn differing_objects_branch_and_meet_again() {
        let a = with(&["p", "q", "r"]);
        let (b, c) = (with(&["p", "s", "q"]), with(&["p", "s", "q"]));
        assert!(!Rc::ptr_eq(table(&a), table(&b)));
        assert!(Rc::ptr_eq(table(&b), table(&c)));
        assert_eq!(keys(&a), ["p", "q", "r"]);
        assert_eq!(keys(&b), ["p", "s", "q"]);
        assert_eq!(b.get("q"), Some(&Value::Int(2)));
    }

    #[test]
    fn a_changed_object_leaves_the_others_alone() {
        let a = with(&["m", "n", "o"]);
        let (mut b, mut c, mut d) = (a.clone(), a.clone(), a.clone());
        b.remove("m");
        c.set_attrs("n", attr::HIDDEN);
        d.remove("o");
        d.insert("w", Value::Null);
        assert_eq!(keys(&a), ["m", "n", "o"]);
        assert_eq!(a.attrs("n"), Some(attr::DEFAULT));
        assert_eq!(c.attrs("n"), Some(attr::HIDDEN));
        assert_eq!(keys(&b), ["n", "o"]);
        assert_eq!(keys(&d), ["m", "n", "w"]);
    }

    #[test]
    fn attributes_are_part_of_what_is_shared() {
        let mut a = PropertyMap::new();
        a.insert_with_attrs("h", Value::Null, attr::HIDDEN);
        let b = with(&["h"]);
        assert_eq!((a.attrs("h"), b.attrs("h")), (Some(attr::HIDDEN), Some(attr::DEFAULT)));
    }

    #[test]
    fn unused_tables_are_let_go() {
        let kept = with(&["prune-a", "prune-b"]);
        drop(with(&["prune-a", "prune-c"]));
        drop(with(&["prune-d"]));
        prune_key_tables();
        assert_eq!(table(&kept).branches.borrow().len(), 0);
        assert!(Rc::ptr_eq(table(&kept), table(&with(&["prune-a"]))));
        ROOT.with(|root| assert!(!root.branches.borrow().contains_key(&branch_id(0, hash_of("prune-d"), attr::DEFAULT))));
    }
}
/// An object's accessor properties (getter, setter) in definition order,
/// which is the order they enumerate in.
#[derive(Debug, Clone, Default)]
pub struct AccessorMap {
    /// Each key with how many data properties existed when it was defined.
    order: Vec<(String, usize)>,
    entries: crate::fast_hash::HashMap<String, (super::super::Value, super::super::Value)>,
}

impl AccessorMap {
    pub(crate) fn values_mut(&mut self) -> impl Iterator<Item = &mut (super::super::Value, super::super::Value)> {
        self.entries.values_mut()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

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
            note_key(key);
            self.order.push((key.to_string(), position));
        }
        self.entries
            .entry(key.to_string())
            .or_insert((super::super::Value::Undefined, super::super::Value::Undefined))
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.order.iter().map(|(k, _)| k)
    }

    pub(crate) fn data_removed_at(&mut self, index: usize) {
        for (_, position) in &mut self.order {
            if *position > index {
                *position -= 1;
            }
        }
    }

    /// Takes `key` out and returns the data position it held, shifting the
    /// accessors after it to make room for a data property there.
    pub(crate) fn take_for_data(&mut self, key: &str) -> Option<usize> {
        let at = self.order.iter().position(|(k, _)| k == key)?;
        let (_, position) = self.order.remove(at);
        self.entries.remove(key);
        for (_, later) in &mut self.order[at..] {
            *later += 1;
        }
        Some(position)
    }

    pub(crate) fn place_at_data(&mut self, key: &str, position: usize) {
        note_key(key);
        let at = self.order.iter().position(|(_, p)| *p > position).unwrap_or(self.order.len());
        self.order.insert(at, (key.to_string(), position));
        self.entries.insert(key.to_string(), (super::super::Value::Undefined, super::super::Value::Undefined));
    }

    /// Each key with its data-property position, in definition order.
    pub fn positioned(&self) -> impl Iterator<Item = (&String, usize)> {
        self.order.iter().map(|(k, p)| (k, *p))
    }
}
