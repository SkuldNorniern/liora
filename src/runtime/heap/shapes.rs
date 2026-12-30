//! Property access remembered by what kind of object it was done on.
//!
//! A key table's id and the number of keys an object has of it say exactly which keys the object
//! has and where (see `property_map`). What an access found on one object therefore holds for every
//! object with the same id, count and prototype, whatever the values are. What was found further
//! up the prototype chain also needs the objects there to keep their keys: those are marked, and
//! any change of a marked object's keys or prototype moves `chain_epoch` on.

use crate::runtime::heap::property_map::attr;
use crate::runtime::heap::{prop_epoch_bucket, prop_key_hash};
use crate::runtime::{Heap, JsStr, Value};
use std::collections::HashSet;

const ENTRIES: usize = 4096;
/// Prototype chains longer than this are not remembered.
const CHAIN_MAX: usize = 32;

#[derive(Clone, Copy)]
enum Found {
    /// The object's own data property at this position.
    Own { at: u32, writable: bool },
    /// A data property at this position of an object up the chain.
    Inherited { holder: u32, at: u32 },
    Nowhere,
    /// The `length` of a typed array, by the built-in getter.
    TypedLength,
    /// Not there, and assigning makes it the object's own next property.
    Addable,
}

struct Entry {
    keys: u64,
    count: u32,
    /// The bucket of the key in the heap's property epochs.
    bucket: u32,
    name: JsStr,
    prototype: super::Parent,
    epoch: u64,
    found: Found,
}

pub(crate) struct ShapeCache {
    entries: Vec<Option<Entry>>,
}

impl std::fmt::Debug for ShapeCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ShapeCache")
    }
}

/// The kind of an object at one moment.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Kind {
    keys: u64,
    count: usize,
    prototype: super::Parent,
}

/// What one place in compiled code remembers of its reads: objects with the shared keys `keys`
/// have the property `at` bytes into their values.
#[repr(C)]
#[derive(Default)]
pub(crate) struct Site {
    pub keys: u64,
    pub at: u64,
    pub above: Inherited,
    /// The variant of `Value` whose prototype has them, unless it was an object, and that
    /// prototype in bytes from the first object on, while `chain_epoch` was `epoch`.
    pub kind: i64,
    pub home: u64,
    pub epoch: u64,
}

/// Objects of the kind `keys`, `count` and `prototype` say get the property from `holder`.
#[repr(C)]
#[derive(Default)]
pub(crate) struct Inherited {
    pub keys: u64,
    pub count: u64,
    /// `Parent` as a number: 0, which no object that inherits has, when nothing is remembered.
    pub prototype: u64,
    pub epoch: u64,
    /// Where the holder is from the first object on, and the property in its values, in bytes.
    pub holder: u64,
    pub at: u64,
}

#[derive(PartialEq)]
enum Way {
    Unknown,
    Own,
    /// The write gives objects of the kind the keys `WriteSite::after`.
    Added,
}

/// The same for writes.
#[repr(C)]
pub(crate) struct WriteSite {
    pub own: Site,
    /// Where the epoch of the property's name is.
    pub written: usize,
    way: Way,
    kind: Kind,
    at: usize,
    epoch: u64,
    bucket: usize,
    after: Option<super::property_map::SharedKeys>,
}

impl Default for WriteSite {
    fn default() -> Self {
        let kind = Kind { keys: 0, count: 0, prototype: super::Parent::default() };
        Self { own: Site::default(), written: 0, way: Way::Unknown, kind, at: 0, epoch: 0, bucket: 0, after: None }
    }
}

/// The two places an entry may be in: with one, two names could push each other out forever.
#[inline(always)]
fn places(keys: u64, name: &JsStr, adding: bool) -> [usize; 2] {
    let mixed = (keys.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ name.address() as u64 ^ u64::from(adding)).wrapping_mul(0xD6E8_FEB8_6659_FD93);
    let mixed = (mixed ^ (mixed >> 32)).wrapping_mul(0xD6E8_FEB8_6659_FD93);
    let first = (mixed >> 48) as usize % ENTRIES;
    [first, first ^ 1]
}

impl ShapeCache {
    pub(crate) fn new() -> Self {
        Self { entries: (0..ENTRIES).map(|_| None).collect() }
    }

    pub(crate) fn clear(&mut self) {
        self.entries.iter_mut().for_each(|entry| *entry = None);
    }

    #[inline(always)]
    fn get(&self, keys: u64, name: &JsStr, adding: bool) -> Option<&Entry> {
        let is_it = |entry: &&Entry| entry.keys == keys && entry.is_adding() == adding && JsStr::ptr_eq(&entry.name, name);
        let [first, second] = places(keys, name, adding);
        self.entries[first].as_ref().filter(is_it).or_else(|| self.entries[second].as_ref().filter(is_it))
    }

    fn put(&mut self, kind: Kind, name: &JsStr, epoch: u64, found: Found) {
        let [first, second] = places(kind.keys, name, matches!(found, Found::Addable));
        let entry = Entry {
            keys: kind.keys,
            count: kind.count as u32,
            bucket: prop_epoch_bucket(prop_key_hash(name)) as u32,
            name: name.clone(),
            prototype: kind.prototype,
            epoch,
            found,
        };
        match &self.entries[first] {
            Some(old) if old.keys != entry.keys || old.is_adding() != entry.is_adding() || !JsStr::ptr_eq(&old.name, name) => {
                self.entries.swap(first, second);
            }
            _ => {}
        }
        self.entries[first] = Some(entry);
    }
}

impl Entry {
    #[inline(always)]
    fn is_adding(&self) -> bool {
        matches!(self.found, Found::Addable)
    }
}

/// Keys with a meaning of their own on some objects: elements and the engine's internal names.
pub(crate) fn has_own_rules(key: &str) -> bool {
    key.is_empty() || key.as_bytes()[0].is_ascii_digit() || crate::runtime::builtins::internal::is_internal_key(key) || key == "Symbol.toStringTag"
}

thread_local! {
    static NAMES: std::cell::RefCell<HashSet<JsStr, std::hash::BuildHasherDefault<crate::fast_hash::FastHasher>>> = Default::default();
}

/// The one handle of a property name in compiled code, so equal names have equal addresses.
pub(crate) fn name(text: &str) -> JsStr {
    NAMES.with_borrow_mut(|names| match names.get(text) {
        Some(name) => name.clone(),
        None => {
            let name = JsStr::from(text);
            names.insert(name.clone());
            name
        }
    })
}

/// Lets go of names no code uses any more.
pub(crate) fn prune_names() {
    NAMES.with_borrow_mut(|names| names.retain(|name| name.handles() > 1));
}

impl Heap {
    #[inline(always)]
    pub(crate) fn kind(&self, id: usize) -> Option<Kind> {
        let object = self.objects.get(id)?;
        Some(Kind { keys: object.props.keys_id(), count: object.props.len(), prototype: object.prototype })
    }

    /// The prototype of an object without own properties, as a number.
    pub(crate) fn bare_prototype(&self, id: usize) -> Option<u64> {
        self.objects.get(id).filter(|object| object.props.len() == 0).map(|object| object.prototype.bits())
    }

    /// What reading `name` of an object gives, when that is remembered for its kind.
    #[inline(always)]
    fn read_known(&self, id: usize, name: &JsStr) -> Option<Value> {
        let object = self.objects.get(id)?;
        let shapes = self.shapes.borrow();
        let entry = shapes.get(object.props.keys_id(), name, false)?;
        if let Found::Own { at, .. } = entry.found {
            return object.props.at(at as usize).cloned();
        }
        if entry.count as usize != object.props.len() || entry.prototype != object.prototype || entry.epoch != self.chain_epoch {
            return None;
        }
        match entry.found {
            Found::Inherited { holder, at } => self.objects.get(holder as usize)?.props.at(at as usize).cloned(),
            Found::TypedLength => i32::try_from(self.typed_length(self.typed_view(id)?)).ok().map(Value::Int),
            _ => Some(Value::Undefined),
        }
    }

    /// The keys of an object and the position of its own property `name`, when that is remembered.
    pub(super) fn own_place(&self, id: usize, name: &JsStr) -> Option<(u64, usize)> {
        let keys = self.objects.get(id)?.props.keys_id();
        match self.shapes.borrow().get(keys, name, false)?.found {
            Found::Own { at, .. } => Some((keys, at as usize)),
            _ => None,
        }
    }

    /// `quick_read` by what the site remembers.
    #[inline(always)]
    pub(crate) fn read_at(&self, value: &Value, name: &JsStr, site: &mut Site) -> Option<Value> {
        if let Value::Object(id) = value
            && let Some(object) = self.objects.get(*id)
            && let up = &site.above
            && up.prototype != 0
            && object.props.keys_id() == up.keys
            && object.props.len() as u64 == up.count
            && object.prototype.bits() == up.prototype
            && self.chain_epoch == up.epoch
        {
            return self.objects.get(up.holder as usize / size_of::<super::HeapObject>())?.props.at(up.at as usize / size_of::<Value>()).cloned();
        }
        if site.keys != 0
            && let Some(object) = self.read_home(value).and_then(|id| self.objects.get(id))
            && object.props.keys_id() == site.keys
            && let Some(found) = object.props.at(site.at as usize / size_of::<Value>())
            && (matches!(value, Value::Object(_)) || *found != Value::Undefined)
        {
            return Some(found.clone());
        }
        let found = self.quick_read(value, name)?;
        self.note_read(value, name, site);
        Some(found)
    }

    /// The object whose own properties a read looks at first.
    #[inline(always)]
    fn read_home(&self, value: &Value) -> Option<usize> {
        match value {
            Value::Object(id) => Some(*id),
            Value::Map(_) | Value::Set(_) | Value::Date(_) | Value::Promise(_) | Value::Int(_) | Value::Number(_) | Value::String(_) => self.plain_home(value),
            _ => None,
        }
    }

    fn note_read(&self, value: &Value, name: &JsStr, site: &mut Site) {
        // A weak one has the variant of the others but another prototype.
        if self.is_weak_collection(value) {
            return;
        }
        let Some(id) = self.read_home(value) else { return };
        let Some(kind) = self.kind(id) else { return };
        let shapes = self.shapes.borrow();
        let Some(entry) = shapes.get(kind.keys, name, false) else { return };
        match entry.found {
            Found::Own { at, .. } => {
                (site.keys, site.at) = (kind.keys, (at as usize * size_of::<Value>()) as u64);
                site.kind = if matches!(value, Value::Object(_)) { -1 } else { value.tag() };
                (site.home, site.epoch) = ((id * size_of::<super::HeapObject>()) as u64, self.chain_epoch);
            }
            Found::Inherited { holder, at } if matches!(value, Value::Object(_)) => {
                site.above = Inherited {
                    keys: kind.keys,
                    count: kind.count as u64,
                    prototype: kind.prototype.bits(),
                    epoch: self.chain_epoch,
                    holder: u64::from(holder) * size_of::<super::HeapObject>() as u64,
                    at: u64::from(at) * size_of::<Value>() as u64,
                }
            }
            _ => {}
        }
    }

    /// `quick_write` by what the site remembers.
    #[inline(always)]
    pub(crate) fn write_at(&mut self, target: &Value, name: &JsStr, value: &Value, site: &mut WriteSite) -> bool {
        if let Value::Object(id) = target
            && let Some(object) = self.objects.get_mut(*id)
            && site.way != Way::Unknown
            && object.props.keys_id() == site.kind.keys
        {
            if site.way == Way::Own {
                if let Some(place) = object.props.at_mut(site.at) {
                    *place = value.clone();
                    self.prop_epochs[site.bucket] += 1;
                    self.charge(Self::value_bytes(value));
                    return true;
                }
            } else if let Some(after) = &site.after
                && object.props.len() == site.kind.count
                && object.prototype == site.kind.prototype
                && self.chain_epoch == site.epoch
                && object.extensible
            {
                object.props.append_known(after, value.clone());
                if object.on_chain.get() {
                    self.chain_epoch += 1;
                }
                self.prop_epochs[site.bucket] += 1;
                self.charge(Self::PROP_BYTES + name.len() + Self::value_bytes(value));
                return true;
            }
        }
        self.write_and_note(target, name, value, site)
    }

    #[inline(never)]
    fn write_and_note(&mut self, target: &Value, name: &JsStr, value: &Value, site: &mut WriteSite) -> bool {
        let before = target.as_object_id().and_then(|id| self.kind(id));
        if !self.quick_write(target, name, value) {
            return false;
        }
        match before.zip(target.as_object_id().and_then(|id| self.objects.get(id))) {
            Some((kind, object)) if object.props.len() == kind.count => {
                if let Some((at, _)) = object.props.find(name) {
                    let bucket = prop_epoch_bucket(prop_key_hash(name));
                    let own = Site { keys: kind.keys, at: (at * size_of::<Value>()) as u64, ..Site::default() };
                    let written = &raw const self.prop_epochs[bucket] as usize;
                    *site = WriteSite { own, written, way: Way::Own, kind, at, epoch: 0, bucket, after: None };
                }
            }
            _ => self.note_added(target, name, before, site),
        }
        true
    }

    /// Remembers that `length` of typed arrays of this kind is the built-in one.
    #[cold]
    fn learn_typed_length(&self, id: usize, name: &JsStr) -> Option<Value> {
        let view = self.typed_view(id)?;
        if !self.has_builtin_typed_length(id) {
            return None;
        }
        let kind = self.kind(id)?;
        self.search_chain(id, name)?;
        self.shapes.borrow_mut().put(kind, name, self.chain_epoch, Found::TypedLength);
        i32::try_from(self.typed_length(view)).ok().map(Value::Int)
    }

    /// What the global record says of `name`, when that is remembered for its kind.
    #[inline(always)]
    pub(super) fn lex_known(&self, id: usize, name: &JsStr) -> Option<super::global_lex::Lex> {
        use super::global_lex::Lex;
        let object = self.objects.get(id)?;
        let shapes = self.shapes.borrow();
        let entry = shapes.get(object.props.keys_id(), name, false)?;
        match entry.found {
            Found::Own { at, writable } => Some(match object.props.at(at as usize)? {
                Value::Uninit => Lex::Uninit,
                value => Lex::Bound { writable, value: value.clone() },
            }),
            Found::Nowhere if entry.count as usize == object.props.len() && entry.prototype == object.prototype && entry.epoch == self.chain_epoch => Some(Lex::Absent),
            _ => None,
        }
    }

    /// A read by a name in compiled code, when it needs no checks and runs no script.
    #[inline(always)]
    pub(crate) fn quick_read(&self, value: &Value, name: &JsStr) -> Option<Value> {
        let found = match value {
            Value::Object(id) => match self.read_known(*id, name) {
                None if !self.typed_views.is_empty() && &**name == "length" => self.learn_typed_length(*id, name),
                found => found,
            },
            Value::Function(index) => self.function_object(false, *index).and_then(|id| self.read_known(id, name)).filter(|v| *v != Value::Undefined),
            Value::DynamicFunction(index) => {
                self.function_object(true, *index).and_then(|id| self.read_known(id, name)).filter(|v| *v != Value::Undefined)
            }
            Value::Map(_) | Value::Set(_) if &**name == "size" => return self.collection_size(value),
            Value::String(_) if &**name == "length" => return self.cached_read(value, name),
            Value::Map(_) | Value::Set(_) | Value::Date(_) | Value::Promise(_) | Value::Int(_) | Value::Number(_) | Value::String(_) => {
                self.plain_home(value).and_then(|id| self.read_known(id, name)).filter(|v| *v != Value::Undefined)
            }
            _ => return self.cached_read(value, name),
        };
        crate::vm::profile::bump(if found.is_some() { crate::vm::profile::Counter::CacheHit } else { crate::vm::profile::Counter::CacheMiss });
        found
    }

    /// `size` of a Map or Set whose prototype still has the built-in getter.
    fn collection_size(&self, value: &Value) -> Option<Value> {
        static GETTERS: std::sync::OnceLock<[Option<u32>; 2]> = std::sync::OnceLock::new();
        let getters = GETTERS.get_or_init(|| [crate::runtime::builtins::resolve("Map", "get_size"), crate::runtime::builtins::resolve("Set", "get_size")]);
        let home = self.plain_home(value)?;
        let (expected, size) = match value {
            Value::Map(id) => (getters[0], self.map_size(*id)),
            Value::Set(id) => (getters[1], self.set_size(*id)),
            _ => return None,
        };
        match self.own_js_accessor(home, "size") {
            Some((Value::Builtin(found), _)) if Some(found) == expected => Some(Value::Int(size as i32)),
            _ => None,
        }
    }

    /// The built-in prototype of a collection, date, promise or number that has nothing of its own.
    pub(crate) fn plain_home(&self, value: &Value) -> Option<usize> {
        let (at, name) = match value {
            Value::Map(id) => match self.map_table(*id)?.weak {
                false => (0, "Map"),
                true => (1, "WeakMap"),
            },
            Value::Set(id) => match self.set_table(*id)?.weak {
                false => (2, "Set"),
                true => (3, "WeakSet"),
            },
            Value::Date(_) => (4, "Date"),
            Value::Promise(_) => (5, "Promise"),
            Value::Int(_) | Value::Number(_) => (6, "Number"),
            Value::String(_) => (7, "String"),
            Value::Generator(id) => return if self.is_exotic(value) { None } else { self.generator_prototype(*id) },
            _ => return None,
        };
        if self.is_exotic(value) {
            return None;
        }
        // A number or text belongs to no realm: it reads from the running one's.
        if at >= 6 && self.realm.number != 0 {
            return self.prototype_of(self.realm.number, name);
        }
        if let Some(home) = self.homes[at].get() {
            return Some(home);
        }
        // Their `prototype` cannot be changed.
        let home = self.prototype_of(0, name)?;
        self.homes[at].set(Some(home));
        Some(home)
    }

    /// The method that a call of `name` on `receiver` finds, when nothing on the way runs script.
    pub(crate) fn quick_method(&self, receiver: &Value, name: &JsStr) -> Option<Value> {
        if let Some(found) = self.quick_read(receiver, name) {
            return Some(found);
        }
        let home = match receiver {
            Value::Object(id) => *id,
            other => self.plain_home(other)?,
        };
        if self.is_proxy_object(home) || self.host_accessor(home, name).is_some() || self.js_accessor(home, name).is_some() {
            return None;
        }
        self.learn_read(&Value::Object(home), name).filter(|found| *found != Value::Undefined)
    }

    /// Reads a property known to be no accessor and remembers where it was. `None` when the key or
    /// the object has rules of its own.
    pub(crate) fn learn_read(&self, value: &Value, name: &JsStr) -> Option<Value> {
        let (id, function) = match value {
            Value::Object(id) => (*id, false),
            Value::Function(index) => (self.function_object(false, *index)?, true),
            Value::DynamicFunction(index) => (self.function_object(true, *index)?, true),
            _ if &**name == "size" => return None,
            _ => {
                let home = Value::Object(self.plain_home(value)?);
                return self.learn_read(&home, name).filter(|found| *found != Value::Undefined);
            }
        };
        if has_own_rules(name) {
            return None;
        }
        let kind = self.kind(id)?;
        let object = self.objects.get(id)?;
        if let Some((at, attrs)) = object.props.find(name) {
            let found = Found::Own { at: at as u32, writable: attrs & attr::WRITABLE != 0 };
            self.shapes.borrow_mut().put(kind, name, 0, found);
            return object.props.at(at).cloned();
        }
        // A function answers these itself when its object does not have them.
        if &**name == "length" || function && matches!(&**name, "name" | "prototype") {
            return None;
        }
        let found = self.search_chain(id, name)?;
        self.shapes.borrow_mut().put(kind, name, self.chain_epoch, found);
        match found {
            Found::Inherited { holder, at } => self.objects.get(holder as usize)?.props.at(at as usize).cloned(),
            _ if function => None,
            _ => Some(Value::Undefined),
        }
    }

    /// Where the prototypes of `id` have `name` as data, marking the objects looked at.
    fn search_chain(&self, id: usize, name: &str) -> Option<Found> {
        if self.standin_array(id).is_some() {
            return None;
        }
        let mut current = self.get_proto(id);
        for _ in 0..CHAIN_MAX {
            let Some(id) = current else { return Some(Found::Nowhere) };
            let object = self.objects.get(id)?;
            object.on_chain.set(true);
            if let Some((at, _)) = object.props.find(name) {
                return Some(Found::Inherited { holder: u32::try_from(id).ok()?, at: at as u32 });
            }
            if self.standin_array(id).is_some() || self.is_proxy_object(id) {
                return None;
            }
            current = object.prototype.id();
        }
        None
    }

    /// Assigns to an object's property by a name in compiled code, when that is remembered for its
    /// kind. Returns whether it did.
    #[inline(always)]
    pub(crate) fn quick_write(&mut self, target: &Value, name: &JsStr, value: &Value) -> bool {
        let Value::Object(id) = target else { return false };
        let Some(object) = self.objects.get_mut(*id) else { return false };
        let shapes = self.shapes.get_mut();
        let keys = object.props.keys_id();
        if let Some(&Entry { found: Found::Own { at, writable: true }, bucket, .. }) = shapes.get(keys, name, false)
            && let Some(place) = object.props.at_mut(at as usize)
        {
            *place = value.clone();
            self.prop_epochs[bucket as usize] += 1;
            self.charge(Self::value_bytes(value));
            return true;
        }
        let Some(entry) = shapes.get(keys, name, true) else { return false };
        if entry.count as usize != object.props.len()
            || entry.prototype != object.prototype
            || entry.epoch != self.chain_epoch
            || !object.extensible
        {
            return false;
        }
        object.props.append(name, value.clone());
        if object.on_chain.get() {
            self.chain_epoch += 1;
        }
        self.prop_epochs[entry.bucket as usize] += 1;
        self.charge(Self::PROP_BYTES + name.len() + Self::value_bytes(value));
        true
    }

    /// Defines a new property by a name in compiled code, when adding it is remembered for its kind.
    #[inline(always)]
    pub(crate) fn quick_add(&mut self, target: &Value, name: &JsStr, value: &Value) -> bool {
        let Value::Object(id) = target else { return false };
        let Some(object) = self.objects.get_mut(*id) else { return false };
        let shapes = self.shapes.get_mut();
        let keys = object.props.keys_id();
        let Some(entry) = shapes.get(keys, name, true) else { return false };
        if entry.count as usize != object.props.len() || entry.prototype != object.prototype || entry.epoch != self.chain_epoch || !object.extensible {
            return false;
        }
        object.props.append(name, value.clone());
        if object.on_chain.get() {
            self.chain_epoch += 1;
        }
        self.prop_epochs[entry.bucket as usize] += 1;
        self.charge(Self::PROP_BYTES + name.len() + Self::value_bytes(value));
        true
    }

    /// `quick_add` by what the site remembers.
    pub(crate) fn define_at(&mut self, target: &Value, name: &JsStr, value: &Value, site: &mut WriteSite) -> bool {
        if site.way == Way::Added {
            return self.write_at(target, name, value, site);
        }
        let before = target.as_object_id().and_then(|id| self.kind(id));
        if !self.quick_add(target, name, value) {
            return false;
        }
        self.note_added(target, name, before, site);
        true
    }

    fn note_added(&self, target: &Value, name: &JsStr, before: Option<Kind>, site: &mut WriteSite) {
        if let Some((kind, object)) = before.zip(target.as_object_id().and_then(|id| self.objects.get(id)))
            && let Some(after) = object.props.shared_keys()
        {
            let bucket = prop_epoch_bucket(prop_key_hash(name));
            *site = WriteSite { way: Way::Added, kind, at: 0, epoch: self.chain_epoch, bucket, after: Some(after), ..WriteSite::default() };
        }
    }

    /// Reads a property by a key that was computed, when the object itself has it as data.
    pub(crate) fn read_computed(&self, target: &Value, name: &JsStr) -> Option<Value> {
        let Value::Object(id) = target else { return None };
        let object = self.objects.get(*id)?;
        if object.proxy || has_own_rules(name) {
            return None;
        }
        object.props.get(name).cloned()
    }

    /// Assigns by a key that was computed, when that replaces or adds plain data and nothing else.
    pub(crate) fn write_computed(&mut self, target: &Value, name: &JsStr, value: &Value) -> bool {
        let Value::Object(id) = target else { return false };
        let Some(object) = self.objects.get_mut(*id) else { return false };
        if object.proxy || has_own_rules(name) || &**name == "length" {
            return false;
        }
        let hash = prop_key_hash(name);
        if let Some((at, attrs)) = object.props.find(name) {
            if attrs & attr::WRITABLE == 0 {
                return false;
            }
            let Some(place) = object.props.at_mut(at) else { return false };
            *place = value.clone();
            self.prop_epochs[prop_epoch_bucket(hash)] += 1;
            self.charge(Self::value_bytes(value));
            return true;
        }
        if !object.extensible
            || self.may_have_accessor_named(name)
            || self.host_accessor(*id, name).is_some()
            || !matches!(self.search_chain(*id, name), Some(Found::Nowhere))
        {
            return false;
        }
        let Some(object) = self.objects.get_mut(*id) else { return false };
        object.props.append(name, value.clone());
        if object.on_chain.get() {
            self.chain_epoch += 1;
        }
        self.prop_epochs[prop_epoch_bucket(hash)] += 1;
        self.charge(Self::PROP_BYTES + name.len() + Self::value_bytes(value));
        true
    }

    /// Remembers an assignment just made to `id`, which was of kind `before`.
    pub(crate) fn learn_write(&self, id: usize, name: &JsStr, before: Option<Kind>) {
        let (Some(before), Some(now), Some(object)) = (before, self.kind(id), self.objects.get(id)) else { return };
        if has_own_rules(name) || self.own_host_accessor(id, name).is_some() {
            return;
        }
        let Some((at, attrs)) = object.props.find(name) else { return };
        if now.count == before.count {
            let found = Found::Own { at: at as u32, writable: attrs & attr::WRITABLE != 0 };
            self.shapes.borrow_mut().put(now, name, 0, found);
        } else if now.count == before.count + 1
            && object.props.is_shared()
            && attrs == attr::DEFAULT
            && &**name != "length"
            && self.search_chain(id, name).is_some()
        {
            self.shapes.borrow_mut().put(before, name, self.chain_epoch, Found::Addable);
        }
    }

    /// Records that the keys, their attributes or the prototype of an object change.
    #[inline]
    pub(crate) fn reshaped(&mut self, id: usize) {
        if self.objects.get(id).is_some_and(|object| object.on_chain.get()) {
            self.chain_epoch += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    fn run(source: &str) -> String {
        let mut realm = crate::realm::Realm::new();
        realm.run_script(&crate::host::CliHost, source).expect("script runs");
        realm.get_global("result").to_string()
    }

    #[test]
    fn colliding_names_stay_remembered() {
        use super::{Found, Kind, ShapeCache, places};
        let names: Vec<_> = (0..20_000).map(|index| crate::runtime::JsStr::from(index.to_string())).collect();
        let kind = Kind { keys: 7, count: 1, prototype: crate::runtime::heap::Parent::default() };
        let twin = names[1..].iter().find(|name| places(7, name, false)[0] == places(7, &names[0], false)[0]).expect("a collision");
        let mut cache = ShapeCache::new();
        for (at, name) in [&names[0], twin].into_iter().enumerate() {
            cache.put(kind, name, 0, Found::Own { at: at as u32, writable: true });
        }
        for (at, name) in [&names[0], twin].into_iter().enumerate() {
            assert!(matches!(cache.get(7, name, false).map(|entry| entry.found), Some(Found::Own { at: found, .. }) if found == at as u32));
        }
    }

    #[test]
    fn what_one_object_taught_holds_only_for_its_kind() {
        let result = run(r#"
            var out = [];
            function read(o) { return o.x; }
            function P() { this.a = 1; } P.prototype.x = 'proto';
            var p = new P(), q = new P(), r = new P();
            read(p); out.push(read(q));
            Object.defineProperty(r, 'x', { get: function () { return 'getter'; } }); out.push(read(r), read(q));
            q.x = 'own'; out.push(read(q), read(p));
            P.prototype.x = 'changed'; out.push(read(p));
            delete P.prototype.x; out.push(read(p));
            Object.prototype.x = 'far'; out.push(read(p)); delete Object.prototype.x; out.push(read(p));
            Object.defineProperty(P.prototype, 'x', { get: function () { return 'later'; }, configurable: true }); out.push(read(p));
            delete P.prototype.x; Object.setPrototypeOf(P.prototype, { x: 'new parent' }); out.push(read(p));
            Object.setPrototypeOf(p, { x: 'own parent' }); out.push(read(p), read(new P()));
            globalThis.result = out.join('|');
        "#);
        assert_eq!(result, "proto|getter|proto|own|proto|changed||far||later|new parent|own parent|new parent");
    }

    #[test]
    fn remembered_additions_stop_when_something_forbids_them() {
        let result = run(r#"
            'use strict';
            var out = [];
            function put(o, v) { try { o.y = v; } catch (e) { out.push(e.name); } }
            function P() { this.a = 1; }
            for (var i = 0; i < 4; i++) { var p = new P(); put(p, i); out.push(p.y + Object.keys(p).join('')); }
            var sealed = Object.preventExtensions(new P()); put(sealed, 9); out.push(sealed.y);
            Object.defineProperty(P.prototype, 'y', { set: function (v) { out.push('set ' + v); }, configurable: true });
            var s = new P(); put(s, 5); out.push(Object.keys(s).join(''));
            Object.defineProperty(P.prototype, 'y', { value: 0, writable: false }); put(new P(), 6);
            delete P.prototype.y; var t = new P(); put(t, 7); out.push(t.y);
            var frozen = Object.freeze({ y: 1 }), plain = { y: 1 }; put(plain, 2); put(frozen, 2); out.push(plain.y, frozen.y);
            globalThis.result = out.join('|');
        "#);
        assert_eq!(result, "0ay|1ay|2ay|3ay|TypeError||set 5|a|TypeError|7|TypeError|2|1");
    }

    #[test]
    fn functions_keep_their_rules() {
        let result = run(r#"
            var out = [];
            function own(f) { return f.tag; } function named(f) { return f.name; }
            class A { static tag = 'A'; } class B extends A {} function c() {} c.tag = 'c'; var d = () => 1;
            out.push(own(A), own(B), own(c), own(d), own(B)); A.tag = 'AA'; out.push(own(B)); B.tag = 'B'; out.push(own(B), own(A));
            out.push(named(A), named(B), named(c), named(d));
            globalThis.result = out.join('|');
        "#);
        assert_eq!(result, "A|A|c||A|AA|B|AA|A|B|c|d");
    }
}
