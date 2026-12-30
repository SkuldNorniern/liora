use crate::runtime::JsStr;
use super::Value;
use super::state::{GeneratorState, PromiseRecord};
use crate::ir::bytecode::BytecodeChunk;
use crate::runtime::builtins;
use crate::fast_hash::{HashMap, HashSet};

fn b(category: &str, name: &str) -> u16 {
    builtins::resolve(category, name).unwrap_or_else(|| panic!("builtin {}::{}", category, name))
}

pub(crate) const MAX_ARRAY_LENGTH: usize = 10_000_000;

mod allocation;
mod arrays;
mod bootstrap;
pub mod buffers;
pub mod shared;
pub mod property_map;
pub(crate) mod shapes;
pub mod global_lex;
mod callable;
pub mod gc;
pub(crate) use callable::refuses_function_write;
pub mod collections;
mod diagnostics;
mod execution;
pub(crate) mod layout;
mod objects;
pub(crate) use objects::Slot;
mod subclass;
mod symbols;

/// The object another inherits, or none, in four bytes: there are very many objects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Parent(Option<std::num::NonZeroU32>);

impl Parent {
    #[inline]
    fn new(id: Option<usize>) -> Self {
        // One more than the id, so that 0 is none.
        Self(id.map(|id| u32::try_from(id + 1).ok().and_then(std::num::NonZeroU32::new).expect("object id")))
    }

    #[inline(always)]
    fn id(self) -> Option<usize> {
        self.0.map(|id| id.get() as usize - 1)
    }
}

const _: () = assert!(std::mem::size_of::<HeapObject>() == 48);

#[derive(Debug)]
struct HeapObject {
    props: property_map::PropertyMap,
    prototype: Parent,
    /// False after `Object.preventExtensions` (or `seal`, `freeze`).
    extensible: bool,
    /// A remembered lookup went through this object (see `shapes`).
    on_chain: std::cell::Cell<bool>,
    /// The host may know properties this object does not have (`Heap::ask_host_for_names`).
    host_names: bool,
    proxy: bool,
}

/// Host bindings behind an accessor property, from `Heap::define_host_accessor`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostAccessor {
    pub get: Option<u32>,
    pub set: Option<u32>,
}

#[derive(Debug)]
/// The values of a run of the interpreter that is waiting for a nested one.
#[derive(Default)]
pub(crate) struct OuterRoots {
    /// Whether they are all listed.
    pub known: bool,
    pub values: Vec<Value>,
    pub walks: Vec<Value>,
}

pub struct Heap {
    /// Shared by nested interpreter entries (eval and Function constructors).
    pub(crate) remaining_steps: Option<u64>,
    /// Approximate bytes the heap may hold (see `Heap::over_limit`); `None` is unlimited.
    pub(crate) max_bytes: Option<usize>,
    /// Approximate bytes allocated so far (objects, properties, elements, string data).
    pub(crate) mem_bytes: usize,
    /// Approximate bytes that were alive after the last collection.
    pub(crate) live_bytes: usize,
    /// Slots the last collection freed.
    free: gc::Free,
    /// Property-cache validity: one epoch per key bucket, bumped by every write to a key
    /// in that bucket (see `touch_prop_key`), and a global epoch for writes that can change
    /// any lookup (prototype changes, function holders, builtin deletes).
    pub(crate) prop_epochs: Vec<u64>,
    pub(crate) prop_epoch_all: u64,
    /// The epochs of `constructor` and `Symbol.species` when every typed array constructor last
    /// checked out as the specification has it.
    pub(crate) species_baseline: std::cell::Cell<Option<[u64; 3]>>,
    /// The epochs of the keys a RegExp method reads, when `RegExp.prototype` was last found untouched.
    pub(crate) regexp_baseline: std::cell::Cell<Option<[u64; 19]>>,
    /// The epochs of the keys an `Array` method reads from the shared prototypes, when they were
    /// last found as the specification has them.
    pub(crate) array_baseline: std::cell::Cell<Option<[u64; 5]>>,
    /// Counts the stores of keys that start with a digit.
    pub(crate) index_key_epoch: u64,
    /// Property reads cached by the interpreter. Entries are checked against the epochs
    /// above, so one cache serves every interpreter entry on this heap.
    pub(crate) shapes: std::cell::RefCell<crate::runtime::heap::shapes::ShapeCache>,
    /// Moves when an object a remembered lookup went through changes its keys or prototype.
    pub(crate) chain_epoch: u64,
    pub(crate) getprop_cache: std::cell::RefCell<crate::vm::props::GetPropCache>,
    /// Whether the out-of-memory RangeError was already thrown in this heap.
    pub(crate) oom_signalled: bool,
    pub(crate) interrupt: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// What `Atomics.wait` and `$262.agent` keep per heap; made when first needed.
    pub(crate) agent: Option<Box<crate::runtime::builtins::agent::Local>>,
    objects: Vec<HeapObject>,
    /// How many collections ran: after one, numbers may name other things.
    collections: u64,
    /// Slots of objects given back by `release_object` since the last collection, handed out
    /// before the free ones.
    released: Vec<usize>,
    host_functions: HashMap<usize, u32>,
    /// `ArrayBuffer` bytes by buffer object id.
    array_buffers: HashMap<usize, buffers::BufferData>,
    /// Typed arrays by object id.
    typed_views: HashMap<usize, buffers::TypedView>,
    data_views: HashMap<usize, buffers::DataViewRecord>,
    /// Each element kind's prototype, in `ElementKind::ALL` order.
    typed_prototypes: [Option<usize>; 11],
    /// The records of `Temporal` objects, and the intrinsics they need.
    pub(crate) temporal: builtins::temporal::State,
    data_view_prototype_id: Option<usize>,
    /// `Object.prototype`, which ordinary objects inherit.
    object_prototype_id: Option<usize>,
    /// The prototypes of `Map`, `WeakMap`, `Set`, `WeakSet` and `Date`, once used.
    homes: [std::cell::Cell<Option<usize>>; 7],
    /// The keys of `arguments` objects, by twice the number of values and whether they have a callee.
    arguments_keys: [Option<property_map::PropertyMap>; 18],
    /// Continuation of a builtin that just asked the VM for a call.
    /// The values of the running script while it is stopped for a collection.
    pub(crate) running: Vec<Value>,
    /// The maps and sets a native `forEach` of the running script walks by position.
    pub(crate) walked: Vec<Value>,
    /// How many runs of the interpreter are inside each other.
    pub(crate) run_depth: u32,
    /// What each run that started another holds, outermost first; a run that did not say is
    /// missing, which keeps the runs inside it from collecting.
    pub(crate) outer_roots: Vec<OuterRoots>,
    /// Whether a proxy may be the prototype of something.
    proxy_prototypes: bool,
    /// Whether any proxy was made.
    any_proxy: bool,
    native_then: Option<crate::runtime::builtins::native_call::Parked>,
    /// Embedder getters and setters, per object and property name.
    host_accessors: HashMap<usize, HashMap<String, HostAccessor>>,
    /// Script getters and setters (`get x()`, `defineProperty`): per object
    /// and property, the getter and setter, `Undefined` when absent.
    js_accessors: HashMap<usize, property_map::AccessorMap>,
    accessor_names: [u64; 4],
    /// Accessor attributes (enumerable, configurable) where they differ from
    /// an object literal's (both).
    accessor_attrs: HashMap<usize, HashMap<String, u8>>,
    /// `length` of each of the running program's functions, by index.
    pub(crate) static_function_lengths: Vec<u32>,
    arrays: Vec<Vec<Value>>,
    /// Properties of arrays beyond their elements, for the few that have any.
    array_props: HashMap<usize, property_map::PropertyMap>,
    /// The indices of each array's holes (missing elements), for arrays that have any.
    array_holes: HashMap<usize, arrays::HoleSet>,
    /// Attributes arrays need beyond the ordinary ones (see `arrays::ArrayAttrs`).
    array_attrs: HashMap<usize, arrays::ArrayAttrs>,
    /// The object whose accessors mirror an array's accessor elements, for the paths that find accessors by holder.
    array_accessor_holders: HashMap<usize, usize>,
    /// The strings arrays of the tagged templates that ran, by place in the source.
    pub(crate) template_strings: HashMap<i64, Value>,
    maps: Vec<collections::Table>,
    sets: Vec<collections::Table>,
    dates: Vec<f64>,
    symbols: Vec<Option<String>>,
    symbol_for_registry: HashMap<String, usize>,
    symbol_key_registry: HashMap<usize, String>,
    error_object_ids: HashSet<usize>,
    /// Prototypes of Maps, Sets, Dates, Promises and Arrays bound as `this`
    /// by a derived constructor (see `subclass.rs`).
    exotic_prototypes: HashMap<subclass::ExoticKey, usize>,
    /// Own properties of the same values (see `exotic_object`).
    exotic_objects: HashMap<subclass::ExoticKey, usize>,
    /// Prototypes of embedder lists (see `alloc_list`).
    list_prototypes: Vec<usize>,
    /// Objects standing in for an array on a prototype chain -> that array.
    array_standins: HashMap<usize, usize>,
    global_object_id: usize,
    /// Values the embedder keeps alive across script runs (see `Realm::root`).
    pub(crate) roots: HashMap<u64, Value>,
    pub(crate) next_root: u64,
    /// Builtins that are plain functions (`parseInt`, `JSON.stringify`,
    /// `Array.isArray`): called as values, they get no `this` argument.
    /// Indexed by builtin id: whether calls leave the receiver out.
    static_builtins: Vec<bool>,
    /// Symbols made by `Symbol()` (see `symbol_property_key`).
    user_symbols: crate::fast_hash::HashSet<usize>,
    /// Where the last throw happened: (line, column, the source there), from the
    /// chunk that threw (see `interpreter::annotate_error`).
    pub(crate) last_throw_site: Option<(u32, u32, Option<std::rc::Rc<str>>)>,
    /// Where a run was stopped by its interrupt flag: the innermost position
    /// and the call depth, for a host that aborts a runaway script.
    pub(crate) last_interrupt: Option<crate::vm::interpreter::ExecutionPoint>,
    /// The shared source text of the script that last threw (its address).
    pub(crate) last_throw_script: Option<usize>,
    /// The stack of the last throw, as V8 prints it (see `annotate_error`).
    pub(crate) last_throw_stack: Option<String>,
    /// Frames for the error object the next error builtin creates (set by the
    /// interpreter just before calling one), so its `stack` names the call site.
    pub(crate) pending_error_frames: Option<Vec<String>>,
    /// The `newTarget` a `Reflect.construct` call hands to the invocation it returns.
    pub(crate) pending_construct_target: Option<Value>,
    /// What a proxy `newTarget`'s `get` trap answered for `prototype`, read before the target constructs.
    pub(crate) prefetched_prototype: Option<Value>,
    /// Set while a builtin runs from a `new` expression (read by `RegExp`).
    pub(crate) constructing_builtin: bool,
    pub(crate) legacy_regexp: crate::runtime::builtins::LegacyRegExp,
    /// The object `new` made for the builtin constructor now running.
    pub(crate) constructing_receiver: Option<usize>,
    /// `new.target` for the collection constructor about to run.
    pub(crate) collection_target: Option<Value>,
    /// Script names by their text's address, for stack frames.
    pub(crate) script_names_by_text: HashMap<usize, (String, u32)>,
    /// Dynamic functions the `Function` constructors made: their source text names them `anonymous`.
    pub(crate) constructed_functions: std::collections::HashSet<usize>,
    /// Script texts kept alive for as long as their address names them in `script_names_by_text`.
    script_texts: Vec<std::rc::Rc<str>>,
    /// Set while a direct `eval(...)` runs: its `var`s belong to the caller, not the global object.
    pub(crate) direct_eval: bool,
    pub(crate) private_names: u64,
    /// The code that called that `eval` is strict, so the code it runs is checked as strict.
    pub(crate) eval_strict: bool,
    /// The code that called that `eval` is the top level of a script.
    pub(crate) eval_in_global: bool,
    /// What the code around a direct `eval` allows (`EVAL_*` in `ir::bytecode`).
    pub(crate) eval_flags: u8,
    pub(crate) eval_lexical: Vec<String>,
    pub(crate) eval_foreign: Vec<String>,
    pub(crate) eval_fixed: Vec<String>,
    /// The next program entry is an indirect eval: its `this` is the global object.
    pub(crate) indirect_eval_this: bool,
    /// Builtins reachable as a property of a non-global object: the methods whose
    /// receiver must not be nullish.
    method_builtins: crate::fast_hash::HashSet<u16>,
    /// String, Number, Boolean, Symbol and BigInt wrapper objects, by id,
    /// with the primitive each wraps.
    wrapped_primitives: HashMap<usize, Value>,
    array_prototype_id: Option<usize>,
    /// The prototypes of the built-in iterator objects, by `IteratorKind`,
    /// and of generator objects, fixed at bootstrap so that a
    /// script replacing the `Iterator` global does not change them.
    iterator_prototypes: [Option<usize>; 5],
    /// The state of each built-in iterator object.
    pub(crate) iterators: HashMap<usize, builtins::iterator::BuiltinIterator>,
    /// What generators and async generators inherit from.
    generator_prototypes: [Option<usize>; 2],
    /// What generator, async generator and async functions inherit from (`BytecodeChunk::special_kind`).
    special_functions: [Option<usize>; 3],
    /// The object `realm/generic.js` puts its functions on.
    generic_builtins_id: Option<usize>,
    /// The built-in globals (constructors and namespaces) as they were after bootstrap,
    /// by name. Engine lookups of intrinsics use this table, so a script that replaces
    /// a global does not change how literals, functions or errors behave.
    intrinsics: HashMap<String, usize>,
    array_buffer_prototype_id: Option<usize>,
    typed_array_constructor_id: Option<usize>,
    typed_array_prototype_id: Option<usize>,
    string_prototype_id: std::cell::Cell<Option<usize>>,
    regexp_prototype_id: Option<usize>,
    /// The object holding a function's own properties, made on first
    /// use, by (closure?, index).
    function_objects: HashMap<(bool, usize), usize>,
    /// The same the other way round.
    function_holders: HashMap<usize, (bool, usize)>,
    deleted_builtin_props: HashMap<u16, HashSet<String>>,
    is_html_dda_object_id: Option<usize>,
    pub dynamic_chunks: Vec<std::rc::Rc<BytecodeChunk>>,
    /// The cells of what each closure captured.
    pub dynamic_captures: Vec<Box<[u32]>>,
    /// Captured variables shared between a frame and its closures.
    pub(crate) capture_cells: Vec<Value>,
    pub generator_states: Vec<GeneratorState>,
    pub promises: Vec<PromiseRecord>,
    /// Promise jobs waiting for the next microtask checkpoint.
    pub(crate) jobs: std::collections::VecDeque<crate::runtime::Job>,
    pub(crate) rejection_events: Vec<crate::runtime::RejectionEvent>,
    /// WebAssembly instances, memories, tables, and globals of this realm.
    pub(crate) wasm: crate::wasm::exec::Store,
    eval_scope_bindings: Vec<(String, Value)>,
    pub(crate) global_lex: global_lex::GlobalLex,
}

impl Default for Heap {
    fn default() -> Self {
        let mut heap = Self {
            remaining_steps: None,
            max_bytes: None,
            mem_bytes: 0,
            live_bytes: 0,
            free: gc::Free::default(),
            prop_epochs: vec![0; PROP_EPOCH_BUCKETS],
            prop_epoch_all: 0,
            species_baseline: std::cell::Cell::new(None),
            regexp_baseline: std::cell::Cell::new(None),
            array_baseline: std::cell::Cell::new(None),
            index_key_epoch: 0,
            shapes: std::cell::RefCell::new(crate::runtime::heap::shapes::ShapeCache::new()),
            chain_epoch: 0,
            getprop_cache: std::cell::RefCell::new(crate::vm::props::GetPropCache::new()),
            oom_signalled: false,
            interrupt: None,
            agent: None,
            objects: Vec::new(),
            collections: 0,
            released: Vec::new(),
            host_functions: HashMap::default(),
            host_accessors: HashMap::default(),
            running: Vec::new(),
            walked: Vec::new(),
            run_depth: 0,
            outer_roots: Vec::new(),
            proxy_prototypes: false,
            any_proxy: false,
            native_then: None,
            array_buffers: HashMap::default(),
            typed_views: HashMap::default(),
            data_views: HashMap::default(),
            typed_prototypes: [None; 11],
            data_view_prototype_id: None,
            object_prototype_id: None,
            arguments_keys: Default::default(),
            homes: Default::default(),
            js_accessors: HashMap::default(),
            accessor_names: [0; 4],
            accessor_attrs: HashMap::default(),
            static_function_lengths: Vec::new(),
            arrays: Vec::new(),
            array_props: HashMap::default(),
            array_holes: HashMap::default(),
            array_attrs: HashMap::default(),
            array_accessor_holders: HashMap::default(),
            template_strings: HashMap::default(),
            maps: Vec::new(),
            sets: Vec::new(),
            dates: Vec::new(),
            symbols: Vec::new(),
            symbol_for_registry: HashMap::default(),
            symbol_key_registry: HashMap::default(),
            error_object_ids: HashSet::default(),
            exotic_prototypes: HashMap::default(),
            exotic_objects: HashMap::default(),
            list_prototypes: Vec::new(),
            array_standins: HashMap::default(),
            global_object_id: 0,
            roots: HashMap::default(),
            next_root: 1,
            static_builtins: Vec::new(),
            user_symbols: crate::fast_hash::HashSet::default(),
            last_throw_site: None,
            last_interrupt: None,
            last_throw_script: None,
            last_throw_stack: None,
            pending_error_frames: None,
            pending_construct_target: None,
            prefetched_prototype: None,
            constructing_builtin: false,
            legacy_regexp: Default::default(),
            constructing_receiver: None,
            collection_target: None,
            script_names_by_text: HashMap::default(),
            constructed_functions: std::collections::HashSet::new(),
            script_texts: Vec::new(),
            direct_eval: false,
            private_names: 0,
            eval_strict: false,
            eval_flags: 0,
            eval_lexical: Vec::new(),
            eval_foreign: Vec::new(),
            eval_fixed: Vec::new(),
            eval_in_global: false,
            indirect_eval_this: false,
            method_builtins: crate::fast_hash::HashSet::default(),
            wrapped_primitives: HashMap::default(),
            array_prototype_id: None,
            iterator_prototypes: [None; 5],
            iterators: HashMap::default(),
            generic_builtins_id: None,
            generator_prototypes: [None; 2],
            special_functions: [None; 3],
            intrinsics: HashMap::default(),
            temporal: Default::default(),
            array_buffer_prototype_id: None,
            typed_array_constructor_id: None,
            typed_array_prototype_id: None,
            string_prototype_id: std::cell::Cell::new(None),
            regexp_prototype_id: None,
            function_objects: HashMap::default(),
            function_holders: HashMap::default(),
            deleted_builtin_props: HashMap::default(),
            is_html_dda_object_id: None,
            dynamic_chunks: Vec::new(),
            dynamic_captures: Vec::new(),
            capture_cells: Vec::new(),
            generator_states: Vec::new(),
            promises: Vec::new(),
            jobs: std::collections::VecDeque::new(),
            rejection_events: Vec::new(),
            wasm: Default::default(),
            eval_scope_bindings: Vec::new(),
            global_lex: Default::default(),
        };
        heap.init_globals();
        heap.name_global_constructors();
        heap.add_species();
        heap.classify_builtins();
        heap.order_constructor_keys();
        heap.harden_globals();
        heap.snapshot_intrinsics();
        heap
    }
}

impl Heap {
    pub(crate) fn array_prototype_id(&self) -> Option<usize> {
        self.array_prototype_id
    }

    pub(crate) fn object_prototype_id(&self) -> Option<usize> {
        self.object_prototype_id
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// Records a write to property `key` for the property cache.
    #[inline]
    pub(crate) fn touch_prop_key(&mut self, key: &str) {
        if key.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            self.index_key_epoch += 1;
        }
        let bucket = prop_epoch_bucket(prop_key_hash(key));
        self.prop_epochs[bucket] = self.prop_epochs[bucket].wrapping_add(1);
    }

    #[inline(always)]
    pub(crate) fn touch_prop_hash(&mut self, hash: u64) {
        let bucket = prop_epoch_bucket(hash);
        self.prop_epochs[bucket] = self.prop_epochs[bucket].wrapping_add(1);
    }

    /// The epochs a typed array's constructor and species lookups depend on.
    pub(crate) fn species_epochs(&self) -> [u64; 3] {
        let (constructor, all) = self.prop_epochs_for_hash(prop_key_hash("constructor"));
        [constructor, self.prop_epochs_for_hash(prop_key_hash("Symbol.species")).0, all]
    }

    /// Records a write that may change lookups of any key.
    pub(crate) fn touch_all_props(&mut self) {
        self.prop_epoch_all = self.prop_epoch_all.wrapping_add(1);
    }

    /// The epochs a cached lookup of a key with this hash depends on: (bucket epoch, global epoch).
    #[inline(always)]
    pub(crate) fn prop_epochs_for_hash(&self, hash: u64) -> (u64, u64) {
        (self.prop_epochs[prop_epoch_bucket(hash)], self.prop_epoch_all)
    }
}

/// A large table grows by a quarter: twice its size would mostly stay unused.
#[cold]
fn widen<T>(slots: &mut Vec<T>) {
    let len = slots.len();
    slots.reserve_exact(if len < 1 << 14 { len.max(64) } else { len / 4 });
}

#[inline]
fn push<T>(slots: &mut Vec<T>, value: T) {
    if slots.len() == slots.capacity() {
        widen(slots);
    }
    slots.push(value);
}

/// Puts `value` in a freed slot, or a new one, and returns its index.
#[inline]
fn place<T>(slots: &mut Vec<T>, free: &mut gc::FreeSlots, value: T) -> usize {
    match free.pop() {
        Some(index) => {
            slots[index] = value;
            index
        }
        None => {
            push(slots, value);
            slots.len() - 1
        }
    }
}

/// Number of key buckets in the property-cache epoch table.
pub(crate) const PROP_EPOCH_BUCKETS: usize = 512;

/// FNV-1a over the key bytes: the hash the property cache and the epoch table share.
#[inline(always)]
pub(crate) fn prop_key_hash(key: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in key.bytes() {
        h ^= u64::from(byte);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

#[inline(always)]
pub(crate) fn prop_epoch_bucket(hash: u64) -> usize {
    (hash as usize) & (PROP_EPOCH_BUCKETS - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heap_set_get_prop() {
        let mut heap = Heap::new();
        let id = heap.alloc_object();
        heap.set_prop(id, "x", Value::Int(0));
        assert_eq!(heap.get_prop(id, "x").to_i64(), 0);
        heap.set_prop(id, "x", Value::Int(42));
        assert_eq!(heap.get_prop(id, "x").to_i64(), 42);
    }

    #[test]
    fn heap_prototype_chain() {
        let mut heap = Heap::new();
        let proto = heap.alloc_object();
        heap.set_prop(proto, "y", Value::Int(10));
        let obj = heap.alloc_object_with_prototype(Some(proto));
        heap.set_prop(obj, "x", Value::Int(1));
        assert_eq!(heap.get_prop(obj, "x").to_i64(), 1);
        assert_eq!(heap.get_prop(obj, "y").to_i64(), 10);
    }

    #[test]
    fn format_thrown_value_error_like_object() {
        let mut heap = Heap::new();
        let obj = heap.alloc_object();
        heap.set_prop(obj, "name", Value::String(JsStr::from("Test262Error".to_string())));
        heap.set_prop(obj, "message", Value::String(JsStr::from("expected true".to_string())));
        let value = Value::Object(obj);
        assert_eq!(
            heap.format_thrown_value(&value),
            "Test262Error: expected true"
        );
    }

    #[test]
    fn format_thrown_value_plain_object_uses_constructor_name() {
        let mut heap = Heap::new();
        let constructor_id = heap.alloc_object();
        heap.set_prop(
            constructor_id,
            "name",
            Value::String(JsStr::from("CustomError".to_string())),
        );
        let object_id = heap.alloc_object();
        heap.set_prop(object_id, "constructor", Value::Object(constructor_id));
        let value = Value::Object(object_id);
        assert_eq!(heap.format_thrown_value(&value), "CustomError");
    }

    #[test]
    fn format_thrown_value_plain_object_fallback() {
        let mut heap = Heap::new();
        let constructor_id = heap.alloc_object();
        heap.set_prop(constructor_id, "name", Value::String(JsStr::from("".to_string())));
        let object_id = heap.alloc_object();
        heap.set_prop(object_id, "constructor", Value::Object(constructor_id));
        let value = Value::Object(object_id);
        assert_eq!(heap.format_thrown_value(&value), "[object Object]");
    }

    #[test]
    fn delete_builtin_prop_tracks_deletion() {
        let mut heap = Heap::new();
        let builtin_id = crate::runtime::builtins::resolve("String", "anchor").expect("anchor");
        assert!(!heap.builtin_prop_deleted(builtin_id, "length"));
        heap.delete_builtin_prop(builtin_id, "length");
        assert!(heap.builtin_prop_deleted(builtin_id, "length"));
    }
}

impl Heap {
    /// One line of allocation counts, for `LIORA_HEAP_STATS` debugging.
    pub fn stats_line(&self) -> String {
        let props: usize = self.objects.iter().map(|o| o.props.len()).sum();
        let array_elems: usize = self.arrays.iter().map(|a| a.len()).sum();
        let array_props: usize = self.array_props.values().map(|p| p.len()).sum();
        let map_entries: usize = self.maps.iter().map(|t| t.size()).sum();
        let set_entries: usize = self.sets.iter().map(|t| t.size()).sum();
        let buffer_bytes: usize = self.array_buffers.values().map(|b| b.byte_len()).sum();
        let prop_string_bytes: usize = self.objects.iter().map(|o| o.props.iter().map(|(k, v)| k.len() + Self::value_bytes(v)).sum::<usize>()).sum();
        let array_string_bytes: usize = self.arrays.iter().map(|a| a.iter().map(Self::value_bytes).sum::<usize>()).sum();
        let prop_capacity: usize = self.objects.iter().map(|o| o.props.capacity_hint()).sum();
        format!(
            "charged={} string_bytes={} prop_cap={} script_text_bytes={} unique_chunk_code_bytes={} dyn_chunks={} dyn_captures={} capture_cells={} function_objects={} objects={} props={} arrays={} array_elems={} array_props={} maps={} map_entries={} sets={} set_entries={} symbols={} buffers={} buffer_bytes={} js_accessors={} symbol_registry={}",
            self.mem_bytes,
            prop_string_bytes + array_string_bytes,
            prop_capacity,
            self.script_texts.iter().map(|t| t.len()).sum::<usize>(),
            { let mut seen = crate::fast_hash::HashSet::default(); self.dynamic_chunks.iter().filter(|c| seen.insert(std::rc::Rc::as_ptr(c) as usize)).map(|c| c.code.len()).sum::<usize>() },
            self.dynamic_chunks.len(),
            self.dynamic_captures.iter().map(|c| c.len()).sum::<usize>(),
            self.capture_cells.len(),
            self.function_objects.len(),
            self.objects.len(),
            props,
            self.arrays.len(),
            array_elems,
            array_props,
            self.maps.len(),
            map_entries,
            self.sets.len(),
            set_entries,
            self.symbols.len(),
            self.array_buffers.len(),
            buffer_bytes,
            self.js_accessors.len(),
            self.symbol_for_registry.len(),
        )
    }
}

#[cfg(test)]
mod stats_line_tests {
    use super::*;

    #[test]
    fn stats_line_counts_objects_and_arrays() {
        let mut heap = Heap::new();
        let before = heap.stats_line();
        heap.alloc_object();
        let after = heap.stats_line();
        assert!(before.contains("objects="), "{before}");
        assert_ne!(before, after);
    }
}
