use crate::runtime::JsStr;
use crate::runtime::builtins;
use crate::runtime::heap::prop_key_hash;
use crate::runtime::{Heap, Value};

fn b(category: &str, name: &str) -> u32 {
    builtins::resolve(category, name).expect("primitive method builtins are registered in BUILTINS")
}

const CACHE_SLOTS: usize = 4096;

/// Lookups the cache must not serve: array `length` and element indices follow element
/// writes, which the property epochs do not track. `length` is excluded for every receiver
/// because an array in the prototype chain changes its length without touching any key.
#[inline(always)]
fn cacheable(is_array: bool, key: &str) -> bool {
    if key == "length" {
        return false;
    }
    !(is_array && key.as_bytes().first().is_some_and(|b| b.is_ascii_digit()))
}

#[inline(always)]
fn slot_index(obj_id: usize, is_array: bool, hash: u64) -> usize {
    // Short names differ only in the hash's low and top bits: the last multiply
    // spreads both into the bits used.
    let mixed = hash ^ (hash >> 32) ^ (obj_id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u64::from(is_array);
    (mixed.wrapping_mul(0xD6E8_FEB8_6659_FD93) >> 52) as usize & (CACHE_SLOTS - 1)
}

struct Slot {
    obj_id: usize,
    is_array: bool,
    key_hash: u64,
    key: Box<str>,
    bucket_epoch: u64,
    global_epoch: u64,
    value: Option<Value>,
    /// The receiver's own writable data property: a write may store straight into it.
    writable: bool,
}

fn empty_slot() -> Slot {
    Slot {
        obj_id: usize::MAX,
        is_array: false,
        key_hash: 0,
        key: Box::from(""),
        bucket_epoch: 0,
        global_epoch: 0,
        value: None,
        writable: false,
    }
}

/// Per-heap cache of own and inherited property reads on objects and arrays. An entry
/// is valid while the heap's epochs for its key bucket and the global epoch are unchanged
/// (every write goes through a heap mutator that bumps them).
pub(crate) struct GetPropCache {
    slots: Vec<Slot>,
}

impl std::fmt::Debug for GetPropCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GetPropCache")
    }
}

impl GetPropCache {
    pub fn new() -> Self {
        Self {
            slots: (0..CACHE_SLOTS).map(|_| empty_slot()).collect(),
        }
    }

    #[inline(always)]
    pub fn get(&mut self, obj_id: usize, is_array: bool, key: &str, heap: &Heap) -> Value {
        if !cacheable(is_array, key) {
            return if is_array { heap.get_array_prop(obj_id, key) } else { heap.get_prop(obj_id, key) };
        }
        let hash = prop_key_hash(key);
        let (bucket_epoch, global_epoch) = heap.prop_epochs_for_hash(hash);
        let slot = &mut self.slots[slot_index(obj_id, is_array, hash)];
        if slot.obj_id == obj_id
            && slot.key_hash == hash
            && slot.is_array == is_array
            && slot.bucket_epoch == bucket_epoch
            && slot.global_epoch == global_epoch
            && *slot.key == *key
            && let Some(ref v) = slot.value
        {
            crate::vm::profile::bump(crate::vm::profile::Counter::CacheHit);
            crate::vm::profile::copy_string(v);
            return v.clone();
        }
        if !is_array && (heap.typed_view(obj_id).is_some() || heap.may_read_standin(key)) {
            // Elements live in a buffer other views can change: never cached.
            return heap.get_prop(obj_id, key);
        }
        crate::vm::profile::bump(crate::vm::profile::Counter::CacheMiss);
        let result = if is_array {
            heap.get_array_prop(obj_id, key)
        } else {
            heap.get_prop(obj_id, key)
        };
        slot.obj_id = obj_id;
        slot.is_array = is_array;
        slot.key_hash = hash;
        slot.key = Box::from(key);
        slot.bucket_epoch = bucket_epoch;
        slot.global_epoch = global_epoch;
        slot.value = Some(result.clone());
        slot.writable = false;
        result
    }

    /// The slot for a key when its entry is still valid.
    #[inline(always)]
    fn valid(&mut self, obj_id: usize, is_array: bool, key: &str, heap: &Heap) -> Option<(&mut Slot, u64)> {
        let hash = prop_key_hash(key);
        let (bucket_epoch, global_epoch) = heap.prop_epochs_for_hash(hash);
        let slot = &mut self.slots[slot_index(obj_id, is_array, hash)];
        (slot.obj_id == obj_id
            && slot.key_hash == hash
            && slot.is_array == is_array
            && slot.bucket_epoch == bucket_epoch
            && slot.global_epoch == global_epoch
            && slot.value.is_some()
            && *slot.key == *key)
            .then_some((slot, hash))
    }

    pub fn invalidate(&mut self, obj_id: usize, is_array: bool, key: &str) {
        let slot = &mut self.slots[slot_index(obj_id, is_array, prop_key_hash(key))];
        if slot.obj_id == obj_id && slot.is_array == is_array && *slot.key == *key {
            slot.value = None;
        }
    }

    pub fn invalidate_all(&mut self) {
        for slot in &mut self.slots {
            slot.value = None;
        }
    }
}

impl Heap {
    /// A cached read. Entries are only made after the proxy and accessor checks, and defining
    /// either makes them stale, so a hit needs none of those checks.
    #[inline(always)]
    pub(crate) fn cached_read(&self, obj: &Value, key: &str) -> Option<Value> {
        let (id, is_array) = match obj {
            Value::Object(id) => (*id, false),
            Value::Array(id) if key == "length" => return Some(Self::length_value(self.array_len(*id))),
            Value::Array(id) => (*id, true),
            Value::String(text) if key == "length" => return Some(Value::Int(text.units() as i32)),
            // A string has no named properties of its own but `length`.
            Value::String(_) if key.as_bytes().first().is_some_and(|b| !b.is_ascii_digit()) => (self.string_prototype()?, false),
            _ => return None,
        };
        let mut cache = self.getprop_cache.borrow_mut();
        let (slot, _) = cache.valid(id, is_array, key, self)?;
        crate::vm::profile::bump(crate::vm::profile::Counter::CacheHit);
        slot.value.clone().filter(|value| !matches!((obj, value), (Value::String(_), Value::Undefined)))
    }

    /// A global's value through the cache; accessors are never kept there.
    pub(crate) fn read_global(&self, name: &JsStr) -> Value {
        let id = self.global_object();
        let global = Value::Object(id);
        if let Some(value) = self.quick_global(name) {
            return value;
        }
        if self.host_accessor(id, name).is_some() || self.js_accessor(id, name).is_some() {
            return self.get_global(name);
        }
        self.learn_read(&global, name).unwrap_or_else(|| self.get_prop(id, name))
    }

    /// Stores into an own writable data property the cache knows. Returns whether it did.
    #[inline(always)]
    pub(crate) fn cached_write(&mut self, obj: &Value, key: &str, value: &Value) -> bool {
        let Value::Object(id) = obj else { return false };
        let hash = {
            let mut cache = self.getprop_cache.borrow_mut();
            match cache.valid(*id, false, key, self) {
                Some((slot, hash)) if slot.writable => hash,
                _ => return false,
            }
        };
        if !self.replace_own_value(*id, key, value.clone()) {
            return false;
        }
        self.touch_prop_hash(hash);
        self.remember_write(*id, key, hash, value);
        true
    }

    /// Caches an own property just written, when later writes may skip the checks.
    /// Index keys are left out: `arguments` and typed arrays give them meaning.
    pub(crate) fn note_written(&self, id: usize, key: &str, value: &Value) {
        if key == "length" || key.as_bytes().first().is_none_or(u8::is_ascii_digit) || !self.has_plain_writable(id, key) {
            return;
        }
        self.remember_write(id, key, prop_key_hash(key), value);
    }

    fn remember_write(&self, id: usize, key: &str, hash: u64, value: &Value) {
        let (bucket_epoch, global_epoch) = self.prop_epochs_for_hash(hash);
        let mut cache = self.getprop_cache.borrow_mut();
        let slot = &mut cache.slots[slot_index(id, false, hash)];
        if *slot.key != *key {
            slot.key = Box::from(key);
        }
        slot.obj_id = id;
        slot.is_array = false;
        slot.key_hash = hash;
        slot.bucket_epoch = bucket_epoch;
        slot.global_epoch = global_epoch;
        slot.value = Some(value.clone());
        slot.writable = true;
    }
}

/// Shared property resolution for both const-key (GetProp) and dynamic-key (GetPropDynamic).
/// When `cache` is `Some`, the result is cached (used for const-key access).
#[inline(always)]
pub(crate) fn resolve_get_prop(
    obj: &Value,
    key: &str,
    cache: Option<&mut GetPropCache>,
    heap: &Heap,
) -> Value {
    if let Some(own) = heap.exotic_object(obj)
        && heap.object_has_own_property(own, key)
    {
        return heap.get_prop(own, key);
    }
    // Map, Set, Date and Promise values created by a subclass: look the key
    // up on the subclass prototype first (Arrays do this in `get_array_prop`).
    if key != "size"
        && !matches!(obj, Value::Array(_) | Value::Object(_))
        && let Some(proto) = heap.exotic_prototype(obj)
    {
        let found = heap.get_prop(proto, key);
        if !matches!(found, Value::Undefined) {
            return found;
        }
    }
    match obj {
        Value::Object(id) => {
            if let Some(c) = cache {
                c.get(*id, false, key, heap)
            } else {
                heap.get_prop(*id, key)
            }
        }
        Value::Array(id) => {
            if let Some(c) = cache {
                c.get(*id, true, key, heap)
            } else {
                heap.get_array_prop(*id, key)
            }
        }
        Value::Map(_) | Value::Set(_) if heap.is_weak_collection(obj) => or_prototype(|| Value::Undefined, "Object", key, heap),
        Value::Map(id) if key == "size" => Value::Int(heap.map_size(*id) as i32),
        Value::Map(_) => or_prototype(|| primitive_map_method(key), "Map", key, heap),
        Value::Set(id) if key == "size" => Value::Int(heap.set_size(*id) as i32),
        Value::Set(_) => or_prototype(|| primitive_set_method(key), "Set", key, heap),
        Value::String(s) if key == "length" => Value::Int(s.units() as i32),
        Value::String(s) => {
            if let Ok(idx) = key.parse::<usize>() {
                // Indices count UTF-16 code units, as in JavaScript.
                s.char_at(idx).map_or_else(|| or_prototype(|| Value::Undefined, "String", key, heap), Value::String)
            } else {
                if let Some(cache) = cache
                    && let Some(proto) = heap.string_prototype()
                    && heap.host_accessor(proto, key).is_none()
                    && heap.js_accessor(proto, key).is_none()
                {
                    let found = cache.get(proto, false, key, heap);
                    if !matches!(found, Value::Undefined) {
                        return found;
                    }
                }
                or_prototype(|| primitive_string_method(key), "String", key, heap)
            }
        }
        Value::Date(_) => or_prototype(|| primitive_date_method(key), "Date", key, heap),
        Value::Number(_) | Value::Int(_) => or_prototype(|| primitive_number_method(key), "Number", key, heap),
        Value::Bool(_) => or_prototype(|| primitive_bool_method(key), "Boolean", key, heap),
        Value::Function(i) => {
            let own = heap.get_function_prop(*i, key);
            // `name` and `length` are the function's own, even when Function.prototype has its own.
            if own == Value::Undefined && key != "name" && key != "length" && heap.function_has_own_property(*i, key) {
                return Value::Undefined;
            }
            let own = if own == Value::Undefined && key != "name" && key != "length" { heap.inherited_function_prop(false, *i, key) } else { own };
            if own != Value::Undefined {
                own
            } else if key == "length" && !heap.function_prop_deleted(false, *i, key) {
                heap.static_function_lengths.get(*i).map(|n| Value::Int(*n as i32)).unwrap_or(Value::Int(0))
            } else if key == "name" && !heap.function_prop_deleted(false, *i, key) {
                Value::String(JsStr::from(String::new()))
            } else {
                or_function_prototype(|| function_prototype_prop(key), obj, key, heap)
            }
        }
        Value::DynamicFunction(dyn_idx) => {
            let own = heap.get_dynamic_function_prop(*dyn_idx, key);
            if own == Value::Undefined && key != "name" && key != "length" && heap.dynamic_function_has_own_property(*dyn_idx, key) {
                return Value::Undefined;
            }
            let own = if own == Value::Undefined && key != "name" && key != "length" { heap.inherited_function_prop(true, *dyn_idx, key) } else { own };
            if own != Value::Undefined {
                own
            } else if key == "length" && !heap.function_prop_deleted(true, *dyn_idx, key) {
                heap.dynamic_chunks.get(*dyn_idx).map(|c| Value::Int(c.length as i32)).unwrap_or(Value::Int(0))
            } else if key == "name" && !heap.function_prop_deleted(true, *dyn_idx, key) {
                Value::String(JsStr::from(String::new()))
            } else {
                or_function_prototype(|| function_prototype_prop(key), obj, key, heap)
            }
        }
        // The object of a bound function inherits from its target's prototype.
        Value::BoundFunction(bound) => heap.get_prop(bound.object, key),
        Value::BoundBuiltin(_, id, _) if builtins::is_anonymous_function(*id) && matches!(key, "length" | "name") => builtin_prop(*id, key, heap),
        Value::BoundBuiltin(_, _, _) => {
            or_function_prototype(|| function_prototype_prop(key), obj, key, heap)
        }
        // A builtin's own properties come before what it inherits.
        Value::Builtin(id) if !matches!(key, "call" | "apply" | "bind" | "toString") => match builtin_prop(*id, key, heap) {
            Value::Undefined => or_function_prototype(|| Value::Undefined, obj, key, heap),
            own => own,
        },
        Value::Builtin(id) => or_function_prototype(|| builtin_prop(*id, key, heap), obj, key, heap),
        Value::Generator(_) => Value::Undefined,
        Value::Promise(promise_id) => or_prototype(|| promise_prop(*promise_id, key), "Promise", key, heap),
        Value::BigInt(_) => {
            let found = match key {
                "toString" | "toLocaleString" => Value::Builtin(b("BigInt", if key == "toString" { "toString" } else { "toLocaleString" })),
                "valueOf" => Value::Builtin(b("BigInt", "valueOf")),
                _ => Value::Undefined,
            };
            or_prototype(|| found, "BigInt", key, heap)
        }
        Value::Symbol(id) => match key {
            "toString" => Value::Builtin(b("Symbol", "toString")),
            "valueOf" => Value::Builtin(b("Symbol", "valueOf")),
            "description" => heap
                .symbol_description(*id)
                .map(|text| Value::String(JsStr::from_carrier(text)))
                .unwrap_or(Value::Undefined),
            _ => or_prototype(|| Value::Undefined, "Symbol", key, heap),
        },
        _ => Value::Undefined,
    }
}

/// What a function inherits from the `Function.prototype` of its realm, else what `builtin` gives.
fn or_function_prototype(builtin: impl FnOnce() -> Value, function: &Value, key: &str, heap: &Heap) -> Value {
    match heap.prototype_of(heap.function_realm(function), "Function") {
        Some(proto) => heap.get_prop(proto, key),
        None => builtin(),
    }
}

/// What a primitive or function inherits: the property on its constructor's
/// prototype object (and on up to `Object.prototype`), so methods a script
/// adds or replaces there are used. `builtin` answers what is not stored there.
fn or_prototype(builtin: impl FnOnce() -> Value, constructor: &str, key: &str, heap: &Heap) -> Value {
    let realm = if matches!(constructor, "Map" | "Set" | "Date" | "Promise") { 0 } else { heap.realm.number };
    if let Some(proto) = heap.prototype_of(realm, constructor)
    {
        let found = heap.get_prop(proto, key);
        if found != Value::Undefined || matches!(constructor, "Map" | "Set" | "Date" | "Promise" | "Number" | "Boolean" | "String") {
            return found;
        }
    }
    builtin()
}

fn promise_prop(promise_id: usize, key: &str) -> Value {
    let id_val = Box::new(Value::Promise(promise_id));
    match key {
        "then" => Value::BoundBuiltin(false, b("Promise", "then"), id_val),
        "catch" => Value::BoundBuiltin(false, b("Promise", "catch"), id_val),
        "finally" => Value::BoundBuiltin(false, b("Promise", "finally"), id_val),
        _ => Value::Undefined,
    }
}

fn function_prototype_prop(key: &str) -> Value {
    match key {
        "bind" => Value::Builtin(b("Function", "bind")),
        "call" => Value::Builtin(b("Function", "call")),
        "apply" => Value::Builtin(b("Function", "apply")),
        "toString" => Value::Builtin(b("Function", "toString")),
        _ => Value::Undefined,
    }
}

fn builtin_prop(id: u32, key: &str, heap: &Heap) -> Value {
    if (key == "length" || key == "name") && heap.builtin_prop_deleted(id, key) {
        return Value::Undefined;
    }
    match key {
        "length" => Value::Int(builtins::length(id)),
        "name" => Value::String(JsStr::from(builtins::name(id).to_string())),
        "prototype" if builtins::name(id) == "ArrayBuffer" => heap.array_buffer_prototype_value(),
        "prototype" if is_typed_array_constructor(id) => heap.typed_array_prototype_value(),
        "BYTES_PER_ELEMENT" if is_typed_array_constructor(id) => Value::Int(8),
        "call" => Value::Builtin(b("Function", "call")),
        "bind" => Value::Builtin(b("Function", "bind")),
        "apply" => Value::Builtin(b("Function", "apply")),
        "toString" => Value::Builtin(b("Function", "toString")),
        _ => Value::Undefined,
    }
}

fn is_typed_array_constructor(id: u32) -> bool {
    if builtins::category(id) != "TypedArray" {
        return false;
    }
    let name = builtins::name(id);
    name != "ArrayBuffer" && name != "DataView"
}

pub(crate) fn primitive_string_method(key: &str) -> Value {
    match key {
        "includes" => Value::Builtin(b("String", "includes")),
        "padStart" => Value::Builtin(b("String", "padStart")),
        "padEnd" => Value::Builtin(b("String", "padEnd")),
        "indexOf" => Value::Builtin(b("Array", "indexOf")),
        "lastIndexOf" => Value::Builtin(b("Array", "lastIndexOf")),
        "split" => Value::Builtin(b("String", "split")),
        "Symbol.iterator" => Value::Builtin(b("String", "symbol_iterator")),
        "match" => Value::Builtin(b("String", "match")),
        "matchAll" => Value::Builtin(b("String", "matchAll")),
        "search" => Value::Builtin(b("String", "search")),
        "replace" => Value::Builtin(b("String", "replace")),
        "replaceAll" => Value::Builtin(b("String", "replaceAll")),
        "trim" => Value::Builtin(b("String", "trim")),
        "startsWith" => Value::Builtin(b("String", "startsWith")),
        "endsWith" => Value::Builtin(b("String", "endsWith")),
        "toLowerCase" => Value::Builtin(b("String", "toLowerCase")),
        "toUpperCase" => Value::Builtin(b("String", "toUpperCase")),
        "charAt" => Value::Builtin(b("String", "charAt")),
        "charCodeAt" => Value::Builtin(b("String", "charCodeAt")),
        "codePointAt" => Value::Builtin(b("String", "codePointAt")),
        "at" => Value::Builtin(b("String", "at")),
        "repeat" => Value::Builtin(b("String", "repeat")),
        "anchor" => Value::Builtin(b("String", "anchor")),
        "big" => Value::Builtin(b("String", "big")),
        "blink" => Value::Builtin(b("String", "blink")),
        "bold" => Value::Builtin(b("String", "bold")),
        "fixed" => Value::Builtin(b("String", "fixed")),
        "fontcolor" => Value::Builtin(b("String", "fontcolor")),
        "fontsize" => Value::Builtin(b("String", "fontsize")),
        "italics" => Value::Builtin(b("String", "italics")),
        "link" => Value::Builtin(b("String", "link")),
        "small" => Value::Builtin(b("String", "small")),
        "strike" => Value::Builtin(b("String", "strike")),
        "sub" => Value::Builtin(b("String", "sub")),
        "sup" => Value::Builtin(b("String", "sup")),
        "substring" => Value::Builtin(b("String", "substring")),
        "substr" => Value::Builtin(b("String", "substr")),
        "trimLeft" | "trimStart" => Value::Builtin(b("String", "trimStart")),
        "trimRight" | "trimEnd" => Value::Builtin(b("String", "trimEnd")),
        _ => Value::Undefined,
    }
}

pub(crate) fn primitive_date_method(key: &str) -> Value {
    if builtins::DATE_PROTOTYPE_METHODS.iter().any(|name| *name == key) {
        Value::Builtin(b("Date", key))
    } else {
        Value::Undefined
    }
}

pub(crate) fn primitive_number_method(key: &str) -> Value {
    match key {
        "toString" => Value::Builtin(b("Number", "primitiveToString")),
        "valueOf" => Value::Builtin(b("Number", "primitiveValueOf")),
        "toFixed" => Value::Builtin(b("Number", "toFixed")),
        "toPrecision" => Value::Builtin(b("Number", "toPrecision")),
        "toExponential" => Value::Builtin(b("Number", "toExponential")),
        "toLocaleString" => Value::Builtin(b("Number", "toLocaleString")),
        _ => Value::Undefined,
    }
}

pub(crate) fn primitive_bool_method(key: &str) -> Value {
    match key {
        "toString" => Value::Builtin(b("Number", "primitiveToString")),
        "valueOf" => Value::Builtin(b("Number", "primitiveValueOf")),
        _ => Value::Undefined,
    }
}

pub(crate) fn primitive_map_method(key: &str) -> Value {
    match key {
        "set" => Value::Builtin(b("Map", "set")),
        "get" => Value::Builtin(b("Map", "get")),
        "has" => Value::Builtin(b("Collection", "has")),
        "delete" => Value::Builtin(b("Map", "delete")),
        "clear" => Value::Builtin(b("Map", "clear")),
        "forEach" => Value::Builtin(b("Map", "forEach")),
        "entries" | "Symbol.iterator" => Value::Builtin(b("Map", "entries")),
        "values" => Value::Builtin(b("Map", "values")),
        "keys" => Value::Builtin(b("Map", "keys")),
        _ => Value::Undefined,
    }
}

pub(crate) fn primitive_set_method(key: &str) -> Value {
    match key {
        "add" => Value::Builtin(b("Set", "add")),
        "has" => Value::Builtin(b("Collection", "has")),
        "delete" => Value::Builtin(b("Set", "delete")),
        "clear" => Value::Builtin(b("Set", "clear")),
        "forEach" => Value::Builtin(b("Set", "forEach")),
        "entries" => Value::Builtin(b("Set", "entries")),
        "values" | "keys" | "Symbol.iterator" => Value::Builtin(b("Set", "values")),
        _ => Value::Undefined,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_function_returned_through_super_becomes_this() {
        let source = r#"
            var out = [];
            function Callable(name) {
                var proto = this.constructor.prototype, value = proto[name];
                var apply = function () { return value.apply(apply, arguments); };
                Object.setPrototypeOf(apply, proto);
                return apply;
            }
            class Processor extends Callable {
                constructor() { super('copy'); this.x = 1; }
                copy(n) { return 'copied ' + (this.x + n); }
                freeze() { this.frozen = true; return this; }
            }
            var p = new Processor().freeze();
            out.push(typeof p, p(1), p.frozen, p instanceof Processor);
            class Base { constructor() { return () => 'arrow'; } }
            class Kid extends Base { constructor() { super(); this.y = 2; } }
            var k = new Kid(); out.push(typeof k, k(), k.y);
            class F extends Function { twice() { return this() * 2; } }
            out.push(new F('return 21').twice(), k instanceof Kid, k instanceof Object, [] instanceof Object, k instanceof Function);
            globalThis.result = out.join();
        "#;
        let mut realm = crate::realm::Realm::new();
        realm.run_script(&crate::host::CliHost, source).expect("script runs");
        assert_eq!(realm.get_global("result").to_string(), "function,copied 2,true,true,function,arrow,2,42,true,true,true,true");
    }

    #[test]
    fn extra_arguments_stay_out_of_locals() {
        let source = r#"
            var out = [];
            (() => { let a, b; out.push(a, b); })(5, 6);
            (function (x) { var y; function g() { return y; } out.push(x, y, g(), arguments.length, arguments[1]); })(1, 2);
            (function* () { let a; out.push(a); yield; })(5).next();
            class C { constructor() { let a; out.push(a); } } new C(4);
            [1].forEach(() => { let z; out.push(z); });
            (({ p, q }, [r], s = 3, ...t) => { let u; out.push(p + q + r + s, t.length, u); })({ p: 1, q: 2 }, [4], undefined, 7, 8, 9);
            new Function('a', 'var b; globalThis.made = [a, b].join("/")')(1, 2);
            globalThis.result = out.map(String).concat(made).join();
        "#;
        let mut realm = crate::realm::Realm::new();
        realm.run_script(&crate::host::CliHost, source).expect("script runs");
        assert_eq!(realm.get_global("result").to_string(), "undefined,undefined,1,undefined,undefined,2,2,undefined,undefined,undefined,10,3,undefined,1/");
    }

    #[test]
    fn short_names_get_their_own_cache_slots() {
        let slots: crate::fast_hash::HashSet<usize> =
            (b'a'..=b'z').map(|c| super::slot_index(7, false, crate::runtime::heap::prop_key_hash(&char::from(c).to_string()))).collect();
        assert!(slots.len() >= 24, "{} slots for 26 names", slots.len());
    }

    #[test]
    fn array_elements_and_string_members_read_fast_stay_right() {
        let source = r#"
            var out = [], a = [1, , 3], s = 'abc', i;
            for (i = 0; i < 4; i++) { a[i] = a[i] || 'h' + i; }
            out.push(a.join(), a.length, 1 in [1, , 3]);
            var b = [1, , 3]; b[0] = 9; out.push(1 in b, b[1]); b[1] = 5; out.push(1 in b, b[1], b[-1], b[7]);
            a.length = 1; out.push(a.length, a[1]);
            for (i = 0; i < 3; i++) out.push(s.charCodeAt(i), s.length, s.nope);
            String.prototype.nope = 1; out.push(s.nope); delete String.prototype.nope; out.push(s.nope);
            var keep = String.prototype.charCodeAt; String.prototype.charCodeAt = function () { return 'mine'; };
            out.push(s.charCodeAt(0)); String.prototype.charCodeAt = keep; out.push(s.charCodeAt(0));
            out.push('한글'.length, '한'.charCodeAt(0));
            globalThis.result = out.join('|');
        "#;
        let mut realm = crate::realm::Realm::new();
        realm.run_script(&crate::host::CliHost, source).expect("script runs");
        assert_eq!(
            realm.get_global("result").to_string(),
            "1,h1,3,h3|4|false|false||true|5|||1||97|3||98|3||99|3||1||mine|97|2|54620"
        );
    }

    #[test]
    fn cached_reads_and_writes_follow_every_change() {
        let source = r#"
            var out = [], o = { x: 0 }, kid = Object.create(o);
            for (var i = 0; i < 5; i++) { o.x = o.x + 1; if (kid.x !== o.x) out.push('stale child'); }
            out.push(o.x);
            Object.freeze(o); o.x = 9; out.push(o.x);
            var p = { x: 1 }; p.x = 2; p.x = 3;
            Object.defineProperty(p, 'x', { get: function () { return 'got'; }, set: function (v) { out.push('set ' + v); }, configurable: true });
            out.push(p.x); p.x = 4;
            delete p.x; out.push(p.x); p.x = 5; out.push(p.x);
            var q = { x: 1 }; q.x = 2; Object.defineProperty(q, 'x', { writable: false }); q.x = 3; out.push(q.x);
            var r = {}; r.y = 1; r.y = 2; Object.setPrototypeOf(r, { y: 7, z: 8 }); delete r.y; out.push(r.y + r.z);
            (function (a) { arguments[0] = 1; arguments[0] = 2; out.push(a); a = 3; out.push(arguments[0]); })(0);
            var t = new Uint8Array(2); t[0] = 300; t[0] = 301; out.push(t[0]);
            try { missing; } catch (e) { out.push(e.name + ': ' + e.message); }
            globalThis.later = undefined; out.push(typeof later, later);
            Object.defineProperty(globalThis, 'lazy', { get: function () { return i++; }, configurable: true }); out.push(lazy, lazy);
            delete globalThis.later; try { later; } catch (e) { out.push(e.message); }
            globalThis.result = out.join('|');
        "#;
        let mut realm = crate::realm::Realm::new();
        realm.run_script(&crate::host::CliHost, source).expect("script runs");
        let crate::runtime::Value::String(result) = realm.get_global("result") else { panic!("no result") };
        assert_eq!(
            &*result,
            "5|5|got|set 4||5|2|15|2|3|45|ReferenceError: missing is not defined|undefined||5|6|later is not defined"
        );
    }

    #[test]
    fn strings_and_functions_lose_deleted_methods() {
        let (printed, _) = crate::realm::probe::run(
            "const read = () => [typeof 'x'.trim, typeof read.apply, 'x'[5]].join();
            for (let i = 0; i < 900; i++) read();
            const before = read();
            delete String.prototype.trim;
            delete Function.prototype.apply;
            String.prototype[5] = 'p';
            return before + '|' + read();",
        );
        assert_eq!(printed, "function,function,|undefined,undefined,p");
    }
}
