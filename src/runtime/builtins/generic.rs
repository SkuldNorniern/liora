//! Which calls the native builtins do not cover. The native `RegExp`, `Array` and `Promise`
//! methods assume the default protocol: no page-defined `exec`, flags or species. A receiver
//! that changes one of those runs the spec-exact version of `realm/generic.js` instead.
use std::sync::OnceLock;

use super::{BUILTINS, BuiltinContext, BuiltinError, native_call};
use crate::runtime::{Heap, Value};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Creates its result through the receiver's species.
    Array,
    /// Reads the flags and calls `exec`.
    RegExp,
    /// Also creates a RegExp through the receiver's species.
    RegExpSpecies,
    Promise,
    /// Native for arrays and `arguments`.
    ArrayRead,
    /// An `Object` function: native unless an argument is a proxy.
    Object,
    /// A static whose `this` is the constructor to use.
    ArrayStatic,
    PromiseStatic,
    /// `subarray` of a typed array whose species is the default.
    Subarray,
    /// `at` of a typed array.
    TypedAt,
    /// `String.raw`, native for the strings of a tagged template.
    StringRaw,
}

fn kind_of(index: usize) -> Option<Kind> {
    static KINDS: OnceLock<Vec<Option<Kind>>> = OnceLock::new();
    KINDS
        .get_or_init(|| {
            BUILTINS
                .iter()
                .map(|def| {
                    Some(match (def.category, def.name) {
                        ("Array", "map" | "filter" | "slice" | "splice" | "concat" | "flat" | "flatMap") => Kind::Array,
                        ("Array", "from" | "of") => Kind::ArrayStatic,
                        ("Array", "isArray" | "create" | "appendOne" | "appendSpread") => return None,
                        ("Array", _) => Kind::ArrayRead,
                        ("Object", "keys" | "values" | "entries" | "assign" | "copyData" | "getOwnPropertyNames" | "getOwnPropertySymbols" | "getOwnPropertyDescriptors" | "defineProperties" | "defineProperty" | "toString"
                            | "hasOwnProperty" | "hasOwn" | "propertyIsEnumerable" | "freeze" | "seal" | "isFrozen" | "isSealed" | "forInKeys"
                            | "protoGet" | "protoSet" | "__defineGetter__" | "__defineSetter__" | "__lookupGetter__" | "__lookupSetter__") => Kind::Object,
                        ("RegExp", "symbol_replace" | "symbol_match" | "symbol_search" | "test" | "toString" | "get_flags") => Kind::RegExp,
                        ("RegExp", "symbol_matchAll" | "symbol_split") => Kind::RegExpSpecies,
                        ("TypedArray", "subarray") => Kind::Subarray,
                        ("TypedArray", "at") => Kind::TypedAt,
                        ("String", "raw") => Kind::StringRaw,
                        ("Promise", "then" | "catch" | "finally") => Kind::Promise,
                        ("Promise", "resolve_static" | "reject_static" | "all" | "allSettled" | "race" | "any" | "withResolvers") => Kind::PromiseStatic,
                        _ => return None,
                    })
                })
                .collect()
        })
        .get(index)
        .copied()
        .flatten()
}

/// Statics that get `this` although they hang off a constructor.
pub(crate) fn takes_constructor(index: usize) -> bool {
    matches!(kind_of(index), Some(Kind::ArrayStatic | Kind::PromiseStatic))
}

/// A typed array whose `subarray` call needs no script: number arguments, and the constructor
/// and `Symbol.species` the specification starts with.
fn plain_subarray(id: usize, args: &[Value], heap: &Heap) -> bool {
    let Some(view) = heap.typed_view(id) else { return false };
    if heap.typed_length_checked(view).is_none() || !args.iter().skip(1).take(2).all(|a| matches!(a, Value::Undefined | Value::Int(_) | Value::Number(_))) {
        return false;
    }
    if heap.get_proto(id) != heap.typed_prototype(view.kind) || heap.object_has_own_property(id, "constructor") || heap.own_js_accessor(id, "constructor").is_some() {
        return false;
    }
    let epochs = heap.species_epochs();
    if heap.realm.species_baseline.get() == Some(epochs) {
        return true;
    }
    let pristine = typed_species_pristine(heap);
    if pristine {
        heap.realm.species_baseline.set(Some(epochs));
    }
    pristine
}

/// Whether every typed array constructor still has its own prototype, `constructor` and the
/// `Symbol.species` getter of `%TypedArray%`.
fn typed_species_pristine(heap: &Heap) -> bool {
    let Some(getter) = heap.generic_builtin("speciesGetter") else { return false };
    crate::runtime::heap::buffers::ElementKind::ALL.iter().all(|kind| {
        let Some(constructor) = heap.generic_builtin(kind.name()) else { return false };
        let Some(holder) = heap.property_holder(&constructor) else { return false };
        let Value::Object(prototype) = heap.get_prop(holder, "prototype") else { return false };
        heap.js_accessor(prototype, "constructor").is_none()
            && heap.get_prop(prototype, "constructor") == constructor
            && heap.js_accessor(holder, "Symbol.species").is_some_and(|(found, _)| found == getter)
    })
}

/// What a RegExp method reads from `RegExp.prototype` and the constructor.
const WATCHED: [&str; 18] = [
    "exec", "flags", "global", "ignoreCase", "multiline", "dotAll", "unicode", "unicodeSets", "sticky", "hasIndices", "source", "constructor", "Symbol.species",
    "Symbol.match", "Symbol.matchAll", "Symbol.replace", "Symbol.search", "Symbol.split",
];

fn watched_epochs(heap: &Heap) -> [u64; 19] {
    static HASHES: OnceLock<[u64; 18]> = OnceLock::new();
    let hashes = HASHES.get_or_init(|| WATCHED.map(crate::runtime::heap::prop_key_hash));
    let mut epochs = [0; 19];
    for (slot, hash) in epochs.iter_mut().zip(hashes) {
        *slot = heap.prop_epochs_for_hash(*hash).0;
    }
    epochs[18] = heap.prop_epochs_for_hash(0).1;
    epochs
}

/// Whether `RegExp.prototype` still has the methods and accessors the engine made.
fn regexp_prototype_untouched(heap: &Heap) -> bool {
    let epochs = watched_epochs(heap);
    if heap.realm.regexp_baseline.get() == Some(epochs) {
        return true;
    }
    let Some(prototype) = heap.regexp_prototype_id() else { return false };
    let native = |category: &str, name: &str| super::resolve(category, name).map(|id| Value::Builtin(id | heap.realm_tag()));
    let methods = [
        ("exec", "exec"),
        ("Symbol.match", "symbol_match"),
        ("Symbol.matchAll", "symbol_matchAll"),
        ("Symbol.replace", "symbol_replace"),
        ("Symbol.search", "symbol_search"),
        ("Symbol.split", "symbol_split"),
    ];
    let accessors = [
        ("flags", "get_flags"),
        ("global", "get_global"),
        ("ignoreCase", "get_ignoreCase"),
        ("multiline", "get_multiline"),
        ("dotAll", "get_dotAll"),
        ("unicode", "get_unicode"),
        ("unicodeSets", "get_unicodeSets"),
        ("sticky", "get_sticky"),
        ("hasIndices", "get_hasIndices"),
        ("source", "get_source"),
    ];
    let intact = methods.iter().all(|(key, name)| heap.js_accessor(prototype, key).is_none() && Some(heap.get_prop(prototype, key)) == native("RegExp", name))
        && accessors.iter().all(|(key, name)| matches!(heap.own_js_accessor(prototype, key), Some((getter, _)) if Some(getter.clone()) == native("RegExp", name)))
        && heap.get_prop(prototype, "constructor") == heap.intrinsic("RegExp")
        && species_untouched(heap);
    if intact {
        heap.realm.regexp_baseline.set(Some(epochs));
    }
    intact
}

/// Whether `RegExp[Symbol.species]` is still the getter that returns `this`.
fn species_untouched(heap: &Heap) -> bool {
    let Value::Object(constructor) = heap.intrinsic("RegExp") else { return false };
    matches!(heap.own_js_accessor(constructor, "Symbol.species"), Some((Value::Builtin(_), _)))
}

/// A RegExp with nothing of its own but its state, whose prototype is as the engine made it.
pub(super) fn is_plain_regexp(id: usize, species: bool, heap: &Heap) -> bool {
    let _ = species;
    heap.own_property_total(id) == 3
        && !heap.has_own_accessors(id)
        && heap.object_has_own_property(id, "__regexp_pattern")
        && heap.get_proto(id) == heap.regexp_prototype_id()
        && heap.own_property_attrs(id, "lastIndex") == Some(crate::runtime::heap::property_map::attr::WRITABLE)
        && matches!(heap.get_prop(id, "lastIndex"), Value::Int(_) | Value::Number(_) | Value::Undefined | Value::Null | Value::Bool(_) | Value::String(_))
        && regexp_prototype_untouched(heap)
}

/// Whether `Array.prototype` and `Object.prototype` are as the engine made them as far as the
/// native `Array` methods look: no index keys, the default `constructor`, `Symbol.species` and no
/// `Symbol.isConcatSpreadable`.
pub(super) fn array_world_pristine(heap: &Heap) -> bool {
    static HASHES: OnceLock<[u64; 3]> = OnceLock::new();
    let hashes = HASHES.get_or_init(|| ["constructor", "Symbol.species", "Symbol.isConcatSpreadable"].map(crate::runtime::heap::prop_key_hash));
    let all = heap.prop_epochs_for_hash(0).1;
    let epochs = [heap.prop_epochs_for_hash(hashes[0]).0, heap.prop_epochs_for_hash(hashes[1]).0, heap.prop_epochs_for_hash(hashes[2]).0, all, heap.index_key_epoch];
    if heap.realm.array_baseline.get() == Some(epochs) {
        return true;
    }
    let array = heap.intrinsic("Array");
    let (Some(prototype), Some(object_prototype), Value::Object(constructor)) = (heap.array_prototype_id(), heap.object_prototype_id(), &array) else { return false };
    let intact = heap.get_prop(prototype, "constructor") == array
        && heap.js_accessor(prototype, "constructor").is_none()
        && matches!(heap.own_js_accessor(*constructor, "Symbol.species"), Some((Value::Builtin(_), _)))
        && matches!(heap.get_prop(prototype, "Symbol.isConcatSpreadable"), Value::Undefined)
        && heap.js_accessor(prototype, "Symbol.isConcatSpreadable").is_none()
        && !heap.object_has_index_key(prototype)
        && !heap.object_has_index_key(object_prototype);
    if intact {
        heap.realm.array_baseline.set(Some(epochs));
    }
    intact
}

/// What the routing asks of an `Array` method by name, worked out once per builtin.
struct ArrayTraits {
    positions: &'static [usize],
    mishandles_holes: bool,
    sorts: bool,
    to_locale: bool,
    joins: bool,
}

fn array_traits(index: usize) -> &'static ArrayTraits {
    static TRAITS: OnceLock<Vec<ArrayTraits>> = OnceLock::new();
    &TRAITS.get_or_init(|| {
        BUILTINS
            .iter()
            .map(|def| ArrayTraits {
                positions: index_positions(def.name),
                mishandles_holes: mishandles_holes(def.name),
                sorts: matches!(def.name, "sort" | "toSorted"),
                to_locale: def.name == "toLocaleString",
                joins: matches!(def.name, "join" | "toString"),
            })
            .collect()
    })[index]
}

/// The positions of the arguments of an `Array` method that are indices or counts.
fn index_positions(name: &str) -> &'static [usize] {
    match name {
        "at" | "with" | "flat" => &[1],
        "fill" | "indexOf" | "lastIndexOf" | "includes" => &[2],
        "slice" | "splice" | "toSpliced" => &[1, 2],
        "copyWithin" => &[1, 2, 3],
        _ => &[],
    }
}

/// The native methods that read or write the holes of an array wrongly.
fn mishandles_holes(name: &str) -> bool {
    matches!(name, "splice" | "copyWithin" | "slice" | "concat" | "flat" | "flatMap" | "toSpliced" | "find" | "findIndex" | "findLast" | "findLastIndex" | "sort" | "toSorted" | "forEach" | "map" | "filter" | "some" | "every" | "reduce" | "reduceRight")
}

/// Whether the arguments the native method counts with are small whole numbers.
fn counts_simply(index: usize, args: &[Value], length: usize) -> bool {
    array_traits(index).positions.iter().all(|&position| match args.get(position) {
        None | Some(Value::Undefined) => true,
        Some(Value::Int(number)) => BUILTINS[index].name != "with" || (-(length as i64)..length as i64).contains(&i64::from(*number)),
        Some(_) => false,
    })
}

/// An array the native methods may take: nothing of its own beyond elements and named data
/// properties, the default `constructor`, and a world with nothing on the prototypes.
fn is_plain_array(id: usize, heap: &Heap) -> bool {
    !heap.array_restricted(id) && array_world_pristine(heap) && (heap.is_list(id) || heap.array_inherits_constructor(id))
}

fn promise_species_untouched(heap: &Heap) -> bool {
    let Value::Object(constructor) = heap.intrinsic("Promise") else { return false };
    matches!(heap.own_js_accessor(constructor, "Symbol.species"), Some((Value::Builtin(_), _)))
}

fn is_plain_promise(promise: &Value, index: usize, heap: &Heap) -> bool {
    if !promise_species_untouched(heap) {
        return false;
    }
    if heap.exotic_object(promise).is_none() && heap.exotic_prototype(promise).is_none() {
        return true;
    }
    crate::vm::props::resolve_get_prop(promise, "constructor", None, heap) == heap.intrinsic("Promise")
        && (BUILTINS[index].name == "then" || !heap.exotic_has_own(promise, "then"))
}

/// Whether following `promise` natively matches what `then` would do: its constructor is `Promise`.
pub(crate) fn promise_untouched(promise: &Value, heap: &mut Heap) -> bool {
    (heap.exotic_object(promise).is_none() && heap.exotic_prototype(promise).is_none())
        || crate::vm::props::resolve_get_prop(promise, "constructor", None, heap) == heap.intrinsic("Promise")
}

/// Whether `Promise.prototype.then` is still the built-in one.
fn then_untouched(heap: &mut Heap) -> bool {
    static THEN: OnceLock<Option<u32>> = OnceLock::new();
    let then = *THEN.get_or_init(|| super::resolve("Promise", "then"));
    let Some(prototype) = heap.intrinsic("Promise").as_object_id().and_then(|constructor| heap.get_prop(constructor, "prototype").as_object_id()) else { return false };
    heap.js_accessor(prototype, "then").is_none() && matches!(heap.get_prop(prototype, "then"), Value::Builtin(found) if Some(found) == then)
}

/// An array the combinators can walk without script: its default iteration, and elements that are
/// not objects or are promises that keep their own `then` and `constructor`.
fn plain_promise_list(items: &Value, heap: &mut Heap) -> bool {
    let Value::Array(id) = items else { return false };
    let values = super::resolve("Array", "values").unwrap_or(u32::MAX);
    if !is_plain_array(*id, heap) || !heap.array_iterates_with_builtin(*id, values) || heap.array_has_holes(*id) {
        return false;
    }
    let elements = heap.array_elements(*id).map(<[Value]>::to_vec).unwrap_or_default();
    elements.iter().all(|element| match element {
        Value::Promise(_) => !heap.exotic_has_own(element, "then") && promise_untouched(element, heap),
        other => !native_call::is_object(other),
    })
}

/// Whether `Promise.resolve` is still the built-in one.
fn resolves_natively(promise: &Value, heap: &mut Heap) -> bool {
    static RESOLVE: OnceLock<Option<u32>> = OnceLock::new();
    let resolve = *RESOLVE.get_or_init(|| super::resolve("Promise", "resolve_static"));
    matches!(crate::vm::props::resolve_get_prop(promise, "resolve", None, heap), Value::Builtin(found) if Some(found) == resolve)
}

fn array_join_untouched(array: &Value, heap: &mut Heap) -> bool {
    let join = super::resolve("Array", "join");
    matches!(crate::vm::props::resolve_get_prop(array, "join", None, heap), Value::Builtin(found) if Some(found) == join)
}

pub(super) fn is_proxy(value: &Value, heap: &Heap) -> bool {
    matches!(value, Value::Object(id) if heap.is_proxy_object(*id))
}

/// The call that makes a proxy's iterator: its `Symbol.iterator` method is read through the trap.
pub(super) fn proxy_iterate(value: &Value, heap: &Heap) -> Option<Value> {
    if is_proxy(value, heap) { heap.generic_builtin("iterate") } else { None }
}

fn proxy_in_chain(value: &Value, heap: &mut Heap) -> bool {
    let mut current = heap.chain_object(value);
    let mut steps = 0;
    while let Some(id) = current {
        if heap.is_proxy_object(id) {
            return true;
        }
        steps += 1;
        if steps > 10_000 {
            return false;
        }
        current = heap.get_proto(id);
    }
    false
}

/// The arguments the native builtin sees, or the call that replaces it.
pub(super) enum Route<'a> {
    Native(&'a [Value]),
    Generic(BuiltinError),
}

pub(super) fn route<'a>(index: usize, args: &'a [Value], ctx: &mut BuiltinContext) -> Route<'a> {
    let Some(kind) = kind_of(index) else { return Route::Native(args) };
    let heap: &mut Heap = ctx.heap;
    let Some(this) = args.first() else { return Route::Native(args) };
    let receiver = this.clone();
    let native = match (kind, this) {
        (Kind::Array, Value::Array(id)) if BUILTINS[index].name == "concat" => {
            is_plain_array(*id, heap)
                && !heap.array_has_holes(*id)
                && heap.get_array_prop(*id, "Symbol.isConcatSpreadable") == Value::Undefined
                && args[1..].iter().all(|value| match value {
                    Value::Array(other) => is_plain_array(*other, heap) && !heap.array_has_holes(*other) && heap.get_array_prop(*other, "Symbol.isConcatSpreadable") == Value::Undefined,
                    other => !native_call::is_object(other),
                })
        }
        (Kind::Array | Kind::ArrayRead, Value::Array(id)) if !array_traits(index).joins => {
            let traits = array_traits(index);
            let sorts_objects = traits.sorts
                && args.get(1).is_none_or(|compare| *compare == Value::Undefined)
                && heap.array_elements(*id).is_some_and(|elements| elements.iter().any(native_call::is_object));
            !traits.to_locale
                && !sorts_objects
                && is_plain_array(*id, heap)
                && counts_simply(index, args, heap.array_len(*id))
                && !(traits.mishandles_holes && heap.array_has_holes(*id))
        }
        (Kind::Array | Kind::ArrayRead, Value::Object(id)) => {
            !heap.is_proxy_object(*id)
                && ((super::internal::is_arguments_object(heap, *id) && matches!(BUILTINS[index].name, "slice" | "indexOf" | "lastIndexOf" | "includes" | "join" | "forEach" | "map" | "filter" | "some" | "every" | "reduce" | "reduceRight" | "find" | "findIndex" | "at"))
                    || (heap.typed_view(*id).is_some() && BUILTINS[index].name != "toString" && !(BUILTINS[index].name == "fill" && args.get(1).is_some_and(native_call::is_object)))
                    || matches!(BUILTINS[index].name, "values" | "keys" | "entries"))
        }
        (Kind::ArrayRead, Value::Array(id)) if matches!(BUILTINS[index].name, "join" | "toString") => {
            !heap.array_restricted(*id)
                && (!heap.array_has_holes(*id) || array_world_pristine(heap))
                && super::array::joins_natively(heap, *id)
                && !args.get(1).is_some_and(native_call::is_object)
                && (BUILTINS[index].name != "toString" || array_join_untouched(this, heap))
        }
        (Kind::Array | Kind::ArrayRead, Value::String(_)) => !matches!(BUILTINS[index].name, "push" | "pop" | "shift" | "unshift" | "splice" | "reverse" | "sort" | "fill" | "copyWithin"),
        (Kind::Array | Kind::ArrayRead, Value::Array(_) | Value::Undefined | Value::Null) => true,
        // Functions and numbers have properties like any object.
        (Kind::Array | Kind::ArrayRead, _) => false,
        (Kind::Object, _) => {
            let lookup = matches!(BUILTINS[index].name, "__lookupGetter__" | "__lookupSetter__");
            if (args.iter().any(|value| is_proxy(value, heap)) || (lookup && proxy_in_chain(this, heap)))
                && let Some(callee) = heap.generic_builtin(&format!("Object.{}", BUILTINS[index].name))
            {
                return Route::Generic(BuiltinError::Invoke { callee, this_arg: receiver, args: args[1..].to_vec(), new_object: None });
            }
            true
        }
        (Kind::RegExp | Kind::RegExpSpecies, Value::Object(id)) => is_plain_regexp(*id, kind == Kind::RegExpSpecies, heap),
        // Functions and arrays are objects too; a primitive throws natively.
        (Kind::RegExp | Kind::RegExpSpecies, _) => false,
        (Kind::Promise, Value::Promise(_)) => {
            is_plain_promise(&receiver, index, heap)
        }
        (Kind::Promise, _) => false,
        (Kind::ArrayStatic, value) => {
            let own = *value == Value::Undefined || *value == heap.intrinsic("Array");
            own && (BUILTINS[index].name == "of" || {
                let values = super::resolve("Array", "values").unwrap_or(u32::MAX);
                let items = match args.get(1) {
                    Some(Value::Array(array)) => is_plain_array(*array, heap) && heap.array_iterates_with_builtin(*array, values),
                    Some(text @ Value::String(_)) => {
                        let iterate = super::resolve("String", "symbol_iterator");
                        matches!(crate::vm::props::resolve_get_prop(text, "Symbol.iterator", None, heap), Value::Builtin(found) if Some(found) == iterate)
                    }
                    Some(Value::Set(_) | Value::Map(_)) => true,
                    Some(Value::Object(id)) => !heap.is_proxy_object(*id) && heap.typed_view(*id).is_none() && matches!(crate::vm::props::resolve_get_prop(&args[1], "Symbol.iterator", None, heap), Value::Function(_) | Value::DynamicFunction(_)),
                    _ => false,
                };
                items && matches!(args.get(2), None | Some(Value::Undefined | Value::Function(_) | Value::DynamicFunction(_) | Value::Builtin(_) | Value::BoundFunction(_)))
            })
        }
        (Kind::PromiseStatic, value) => {
            *value == heap.intrinsic("Promise")
                && (BUILTINS[index].name != "resolve_static" || args.get(1).is_none_or(|item| !matches!(item, Value::Promise(_)) || promise_untouched(item, heap)))
                && (!matches!(BUILTINS[index].name, "all" | "allSettled" | "race" | "any") || (resolves_natively(value, heap) && then_untouched(heap) && args.get(1).is_some_and(|items| plain_promise_list(items, heap))))
        }
        (Kind::Subarray, Value::Object(id)) => plain_subarray(*id, args, heap),
        (Kind::Subarray, _) => false,
        (Kind::TypedAt, Value::Object(id)) => {
            heap.typed_view(*id).is_some_and(|view| heap.typed_length_checked(view).is_some()) && matches!(args.get(1), None | Some(Value::Undefined | Value::Int(_) | Value::Number(_)))
        }
        (Kind::TypedAt, _) => false,
        (Kind::StringRaw, _) => true,
    };
    if kind == Kind::StringRaw {
        let native = matches!(this, Value::Array(id) if matches!(heap.get_array_prop(*id, "raw"), Value::Array(_)))
            && args[1..].iter().all(|value| !super::native_call::is_object(value) && !matches!(value, Value::Symbol(_)));
        if !native && let Some(callee) = heap.generic_builtin("raw") {
            return Route::Generic(BuiltinError::Invoke { callee, this_arg: Value::Undefined, args: args.to_vec(), new_object: None });
        }
        return Route::Native(args);
    }
    let is_static = matches!(kind, Kind::ArrayStatic | Kind::PromiseStatic);
    let name = match (kind, BUILTINS[index].name) {
        (Kind::ArrayRead, "toString") => "Array.toString",
        (_, name) => name,
    };
    if !native {
        let spec = matches!(kind, Kind::Array | Kind::ArrayRead | Kind::ArrayStatic).then(|| heap.generic_builtin(&format!("Array.{name}"))).flatten();
        if let Some(callee) = spec.or_else(|| heap.generic_builtin(name)) {
            return Route::Generic(BuiltinError::Invoke { callee, this_arg: receiver, args: args[1..].to_vec(), new_object: None });
        }
    }
    Route::Native(if is_static { &args[1..] } else { args })
}

#[cfg(test)]
mod tests {
    fn run(source: &str) -> String {
        crate::driver::Driver::run_to_string(source).expect("run")
    }

    #[test]
    fn array_to_string_calls_replaced_join() {
        assert_eq!(run("function main() { const saved = Array.prototype.join; Array.prototype.join = function () { return 'mine'; }; const text = [1].toString(); Array.prototype.join = saved; return text + [1, 2].toString(); }"), "mine1,2");
    }

    #[test]
    fn array_from_string_follows_string_iterator_replacement() {
        assert_eq!(
            run("function main() { const saved = String.prototype[Symbol.iterator]; String.prototype[Symbol.iterator] = function* () { yield 1; yield 2; }; const swapped = Array.from('abc').join(); delete String.prototype[Symbol.iterator]; const split = Array.from('\\ud834\\udd1e').length; String.prototype[Symbol.iterator] = saved; return swapped + '|' + split + '|' + Array.from('ab').join(); }"),
            "1,2|2|a,b"
        );
    }

    #[test]
    fn array_fill_converts_value_for_every_typed_element() {
        assert_eq!(run("function main() { let count = 0; const view = new Uint8ClampedArray(3); Array.prototype.fill.call(view, { valueOf() { count++; return 2000; } }); return count + ',' + view[0]; }"), "3,255");
    }

    #[test]
    fn primitives_run_setters_and_getters_of_their_prototypes() {
        assert_eq!(
            run("function main() { const seen = []; for (const [proto, value] of [[Symbol.prototype, Symbol()], [BigInt.prototype, 1n], [Number.prototype, 1], [Boolean.prototype, true], [String.prototype, 's']]) { Object.defineProperty(proto, 'slot', { configurable: true, get() { 'use strict'; return typeof this; }, set(v) { 'use strict'; seen.push(typeof this); } }); seen.push(value.slot); value.slot = 1; value['slot'] = 2; delete proto.slot; } return seen.join(); }"),
            "symbol,symbol,symbol,bigint,bigint,bigint,number,number,number,boolean,boolean,boolean,string,string,string"
        );
    }

    #[test]
    fn primitive_reads_go_through_a_proxy_prototype_with_primitive_receiver() {
        assert_eq!(
            run("function main() { const log = []; for (const value of [10, true, 's', Symbol()]) { const proto = Object.getPrototypeOf(value); const saved = Object.getPrototypeOf(proto); Object.setPrototypeOf(proto, new Proxy({}, { get(t, k, receiver) { log.push(typeof receiver === typeof value && receiver === value); return 'got'; } })); log.push(value.key); Object.setPrototypeOf(proto, saved); } return log.join(); }"),
            "true,got,true,got,true,got,true,got"
        );
    }

    #[test]
    fn a_prototype_set_before_it_is_read_stays_hidden() {
        assert_eq!(
            run("function main() { function F() {} function* G() {} const arrow = () => 1; const parts = []; for (const f of [F, G, arrow]) { f.x = 1; f.prototype = { a: 1 }; const d = Object.getOwnPropertyDescriptor(f, 'prototype'); parts.push(Object.keys(f).join(' '), d.writable, d.configurable); } return parts.join() + new F().a; }"),
            "x,true,false,x,true,false,x prototype,true,true1"
        );
    }

    #[test]
    fn date_converts_to_text_like_other_functions() {
        assert_eq!(run("function main() { return [false == Date, Date.toString === Function.prototype.toString, Object.getOwnPropertyNames(Date).sort().join(' ')].join(); }"), "false,true,UTC length name now parse prototype");
    }

    #[test]
    fn loose_equality_of_two_functions_is_identity() {
        assert_eq!(run("function main() { const a = Int8Array, b = Float32Array; return [a == b, a != b, a == a, a == 'x'].join(); }"), "false,true,true,false");
    }
}
