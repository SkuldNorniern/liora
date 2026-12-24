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
    let mut receiver = this.clone();
    let native = match (kind, this) {
        (Kind::Array, Value::Array(id)) => {
            is_plain_array(*id, index, heap) && !(BUILTINS[index].name == "concat" && args.iter().any(|value| is_proxy(value, heap)))
        }
        (Kind::Array | Kind::ArrayRead, Value::Object(id)) => {
            !heap.is_proxy_object(*id)
                && (super::internal::is_arguments_object(heap, *id) || heap.typed_view(*id).is_some() || matches!(BUILTINS[index].name, "values" | "keys" | "entries"))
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
        (Kind::Promise, Value::Promise(_) | Value::Int(_)) => {
            if let Value::Int(id) = this {
                receiver = Value::Promise(*id as usize);
            }
            is_plain_promise(&receiver, index, heap)
        }
        (Kind::Promise, _) => false,
        (Kind::ArrayStatic, value) => {
            (*value == Value::Undefined || *value == heap.intrinsic("Array")) && !args.get(1).is_some_and(|items| is_proxy(items, heap))
        }
        (Kind::PromiseStatic, value) => *value == heap.intrinsic("Promise"),
    };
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
