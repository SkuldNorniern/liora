//! Which calls the native builtins do not cover. The native `RegExp`, `Array` and `Promise`
//! methods assume the default protocol: no page-defined `exec`, flags or species. A receiver
//! that changes one of those runs the spec-exact version of `realm/generic.js` instead.
use std::sync::OnceLock;

use super::{BUILTINS, BuiltinContext, BuiltinError};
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
                        ("Object", "keys" | "values" | "entries" | "assign" | "getOwnPropertyNames" | "getOwnPropertySymbols" | "getOwnPropertyDescriptors" | "defineProperties" | "defineProperty" | "toString"
                            | "hasOwnProperty" | "hasOwn" | "propertyIsEnumerable" | "freeze" | "seal" | "isFrozen" | "isSealed" | "forInKeys") => Kind::Object,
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
    if heap.species_baseline.get() == Some(epochs) {
        return true;
    }
    let pristine = typed_species_pristine(heap);
    if pristine {
        heap.species_baseline.set(Some(epochs));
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

/// A RegExp with nothing of its own but its state, running the native `exec`.
fn is_plain_regexp(id: usize, species: bool, heap: &Heap) -> bool {
    static EXEC: OnceLock<Option<u16>> = OnceLock::new();
    let exec = *EXEC.get_or_init(|| super::resolve("RegExp", "exec"));
    heap.own_property_total(id) == 3
        && heap.object_has_own_property(id, "__regexp_pattern")
        && matches!(heap.get_prop(id, "exec"), Value::Builtin(found) if Some(found) == exec)
        && (!species || heap.get_prop(id, "constructor") == heap.intrinsic("RegExp"))
}

fn is_plain_array(id: usize, index: usize, heap: &Heap) -> bool {
    (heap.is_list(id) || heap.get_array_prop(id, "constructor") == heap.intrinsic("Array"))
        && (BUILTINS[index].name != "concat" || heap.get_array_prop(id, "Symbol.isConcatSpreadable") == Value::Undefined)
}

fn is_plain_promise(promise: &Value, index: usize, heap: &Heap) -> bool {
    if heap.exotic_object(promise).is_none() && heap.exotic_prototype(promise).is_none() {
        return true;
    }
    crate::vm::props::resolve_get_prop(promise, "constructor", None, heap) == heap.intrinsic("Promise")
        && (BUILTINS[index].name == "then" || !heap.exotic_has_own(promise, "then"))
}

/// Whether `Promise.resolve` is still the built-in one.
fn resolves_natively(promise: &Value, heap: &mut Heap) -> bool {
    static RESOLVE: OnceLock<Option<u16>> = OnceLock::new();
    let resolve = *RESOLVE.get_or_init(|| super::resolve("Promise", "resolve_static"));
    matches!(crate::vm::props::resolve_get_prop(promise, "resolve", None, heap), Value::Builtin(found) if Some(found) == resolve)
}

pub(super) fn is_proxy(value: &Value, heap: &Heap) -> bool {
    matches!(value, Value::Object(id) if heap.is_proxy_object(*id))
}

/// The call that makes a proxy's iterator: its `Symbol.iterator` method is read through the trap.
pub(super) fn proxy_iterate(value: &Value, heap: &Heap) -> Option<Value> {
    if is_proxy(value, heap) { heap.generic_builtin("iterate") } else { None }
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
        (Kind::Array, Value::Array(id)) => {
            is_plain_array(*id, index, heap) && !(BUILTINS[index].name == "concat" && args.iter().any(|value| is_proxy(value, heap)))
        }
        (Kind::Array | Kind::ArrayRead, Value::Object(id)) => {
            !heap.is_proxy_object(*id)
                && (super::internal::is_arguments_object(heap, *id)
                    || (heap.typed_view(*id).is_some() && BUILTINS[index].name != "toString")
                    || matches!(BUILTINS[index].name, "values" | "keys" | "entries"))
        }
        (Kind::ArrayRead, Value::Array(id)) if matches!(BUILTINS[index].name, "join" | "toString") => super::array::joins_natively(heap, *id),
        (Kind::Array | Kind::ArrayRead, Value::Array(_) | Value::Undefined | Value::Null | Value::String(_)) => true,
        // Functions and numbers have properties like any object.
        (Kind::Array | Kind::ArrayRead, _) => false,
        (Kind::Object, _) => {
            if args.iter().any(|value| is_proxy(value, heap))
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
            (*value == Value::Undefined || *value == heap.intrinsic("Array")) && !args.get(1).is_some_and(|items| is_proxy(items, heap))
        }
        (Kind::PromiseStatic, value) => {
            *value == heap.intrinsic("Promise") && (!matches!(BUILTINS[index].name, "all" | "allSettled" | "race" | "any") || resolves_natively(value, heap))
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
    if !native && let Some(callee) = heap.generic_builtin(name) {
        return Route::Generic(BuiltinError::Invoke { callee, this_arg: receiver, args: args[1..].to_vec(), new_object: None });
    }
    Route::Native(if is_static { &args[1..] } else { args })
}
