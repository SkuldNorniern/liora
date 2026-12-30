//! `Array.prototype` methods applied to array-likes (`arguments`, DOM
//! lists, `{length: 2, 0: 'a', 1: 'b'}`), as `Array.prototype.slice.call(x)`
//! does. The elements are copied into a temporary array, the array method
//! runs on it, and methods that mutate write the elements and `length`
//! back.
use crate::runtime::JsStr;

use super::native_call::{self, NativeStep, NativeThen};
use super::{BUILTINS, Builtin, BuiltinContext, BuiltinError, error, to_number};
use crate::runtime::{Heap, Value};
use std::sync::OnceLock;

/// Array-likes longer than this are not copied.
const MAX_LENGTH: usize = 1 << 24;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Reads,
    Mutates,
}

fn kind_of(index: usize) -> Option<Kind> {
    static KINDS: OnceLock<Vec<Option<Kind>>> = OnceLock::new();
    KINDS
        .get_or_init(|| {
            BUILTINS
                .iter()
                .map(|def| {
                    if def.category != "Array" {
                        return None;
                    }
                    match def.name {
                        "push" | "pop" | "shift" | "unshift" | "reverse" | "splice" | "fill" | "copyWithin" => Some(Kind::Mutates),
                        "slice" | "concat" | "indexOf" | "lastIndexOf" | "includes" | "join" | "toString" | "at" | "flat"
                        | "toReversed" | "toSpliced" | "with" | "toLocaleString" | "map" | "forEach"
                        | "filter" | "reduce" | "reduceRight" | "some" | "every" | "find" | "findIndex" | "findLast" | "findLastIndex"
                        | "flatMap" | "toSorted" => Some(Kind::Reads),
                        _ => None,
                    }
                })
                .collect()
        })
        .get(index)
        .copied()
        .flatten()
}

/// Builtins that read an array argument's elements as a list.
fn reads_array_arguments(index: usize) -> bool {
    static TABLE: OnceLock<Vec<bool>> = OnceLock::new();
    TABLE
        .get_or_init(|| {
            BUILTINS
                .iter()
                .map(|def| {
                    matches!(
                        (def.category, def.name),
                        ("Function", "apply")
                            | ("Reflect", "apply" | "construct")
                            | ("Object", "fromEntries" | "values" | "entries")
                            | ("Json", "stringify")
                    ) || def.category == "TypedArray"
                })
                .collect()
        })
        .get(index)
        .copied()
        .unwrap_or(false)
}

/// Whether argument `at` of builtin `index` is the one it reads as a list: not the `this` of `apply`.
fn list_position(index: usize, at: usize) -> bool {
    match (BUILTINS[index].category, BUILTINS[index].name) {
        ("Function", "apply") | ("Reflect", "apply") => at == 2,
        ("Reflect", "construct") => at == 1,
        ("Json", "stringify") => at == 1,
        _ => true,
    }
}

fn lazy_method(index: usize) -> Option<super::array_lazy::Method> {
    static METHODS: OnceLock<Vec<Option<super::array_lazy::Method>>> = OnceLock::new();
    METHODS
        .get_or_init(|| BUILTINS.iter().map(|def| if def.category == "Array" { super::array_lazy::Method::named(def.name) } else { None }).collect())
        .get(index)
        .copied()
        .flatten()
}

/// Reads the elements of an array with accessor elements, calling the getters, into a plain temporary array.
fn read_accessor_array(array: usize, mut index: usize, length: usize, skip: Option<f64>, mut values: Vec<Value>, heap: &mut Heap, then: NativeThen) -> NativeStep {
    while index < length {
        if skip == Some(index as f64) {
            values.push(Value::Undefined);
            index += 1;
            continue;
        }
        if let Some((getter, _)) = heap.array_accessor(array, index) {
            index += 1;
            if matches!(getter, Value::Undefined) {
                values.push(Value::Undefined);
                continue;
            }
            return NativeStep::Call {
                callee: getter,
                this_arg: Value::Array(array),
                args: Vec::new(),
                then: Box::new(move |value, heap| {
                    values.push(value);
                    read_accessor_array(array, index, length, skip, values, heap, then)
                }),
            };
        }
        values.push(heap.array_elements(array).and_then(|elements| elements.get(index).cloned()).unwrap_or(Value::Undefined));
        index += 1;
    }
    let temp = heap.alloc_array();
    heap.array_splice(temp, values);
    then(Value::Array(temp), heap)
}

/// The callback methods, which walk the receiver itself so a callback sees it as its third argument.
fn walks_in_place(index: usize) -> bool {
    matches!(
        BUILTINS[index].name,
        "map" | "forEach" | "filter" | "reduce" | "reduceRight" | "some" | "every" | "find" | "findIndex" | "findLast" | "findLastIndex" | "flatMap"
    ) && BUILTINS[index].category == "Array"
}

/// Reads `object.length` and its elements through the property protocol: an accessor
/// (a getter found along the prototype chain) is called, other properties are read
/// directly. `then` receives the elements in order.
pub(crate) fn read_array_like(object: usize, heap: &mut Heap, then: NativeThen) -> NativeStep {
    read_value(
        object,
        "length",
        heap,
        Box::new(move |length_value, heap| {
            // An object `length` converts through script before it is read as a count.
            native_call::to_primitive(
                length_value,
                native_call::Hint::Number,
                heap,
                Box::new(move |primitive, heap| {
                    if matches!(primitive, Value::Symbol(_)) {
                        return NativeStep::Throw(error::type_error(&[Value::String(JsStr::from("Cannot convert a Symbol value to a number".to_string()))], heap));
                    }
                    let n = to_number(&primitive);
                    let length = if n.is_finite() && n > 0.0 { n.trunc() as usize } else { 0 };
                    if length > MAX_LENGTH {
                        return NativeStep::Throw(error::range_error(&[Value::String(JsStr::from("array-like object is too long".to_string()))], heap));
                    }
                    read_elements(object, length, 0, Vec::with_capacity(length), then, heap)
                }),
            )
        }),
    )
}

pub(crate) fn read_value(object: usize, key: &str, heap: &mut Heap, then: NativeThen) -> NativeStep {
    match heap.accessor_getter(object, key).filter(|g| !matches!(g, Value::Undefined)) {
        Some(getter) => NativeStep::Call { callee: getter, this_arg: Value::Object(object), args: Vec::new(), then },
        None => {
            let value = heap.get_prop(object, key);
            then(value, heap)
        }
    }
}

fn read_elements(object: usize, length: usize, mut index: usize, mut values: Vec<Value>, then: NativeThen, heap: &mut Heap) -> NativeStep {
    while index < length {
        let key = index.to_string();
        if let Some(getter) = heap.accessor_getter(object, &key).filter(|g| !matches!(g, Value::Undefined)) {
            return NativeStep::Call {
                callee: getter,
                this_arg: Value::Object(object),
                args: Vec::new(),
                then: Box::new(move |value, heap| {
                    values.push(value);
                    read_elements(object, length, index + 1, values, then, heap)
                }),
            };
        }
        values.push(heap.get_prop(object, &key));
        index += 1;
    }
    let temp = heap.alloc_array();
    heap.array_splice(temp, values);
    then(Value::Array(temp), heap)
}

/// Runs builtin `index` on an array-like receiver, when it is one of the
/// generic array methods; `None` otherwise.
pub(super) fn call(index: usize, args: &[Value], ctx: &mut BuiltinContext) -> Option<Result<Value, BuiltinError>> {
    if matches!(args.first(), Some(Value::Undefined | Value::Null))
        && BUILTINS[index].category == "Array"
        && matches!(BUILTINS[index].name, "indexOf" | "lastIndexOf" | "includes" | "join" | "sort" | "reverse" | "toSorted" | "toReversed" | "at" | "slice" | "splice" | "fill" | "copyWithin" | "push" | "pop" | "shift" | "unshift" | "concat" | "flat" | "with" | "toSpliced" | "toLocaleString" | "toString")
    {
        let message = format!("Array.prototype.{} called on null or undefined", BUILTINS[index].name);
        return Some(Err(BuiltinError::Throw(error::type_error(&[Value::String(JsStr::from(message))], ctx.heap))));
    }
    if let Some(Value::String(text)) = args.first() {
        // Strings are read-only array-likes: only the reading methods apply.
        // indexOf, lastIndexOf and includes stay on the string path: method
        // calls on strings are lowered to these builtins and search the text.
        if kind_of(index)? != Kind::Reads || matches!(BUILTINS[index].name, "indexOf" | "lastIndexOf" | "includes") {
            return None;
        }
        let heap: &mut Heap = ctx.heap;
        if walks_in_place(index) {
            let mut call_args = args.to_vec();
            call_args[0] = Value::Object(heap.wrap_primitive(args[0].clone()));
            return Some(BUILTINS[index].entry.call(&call_args, ctx));
        }
        let temp = heap.alloc_array();
        heap.array_splice(temp, (0..text.units()).filter_map(|at| text.char_at(at)).map(Value::String).collect());
        let mut call_args = args.to_vec();
        call_args[0] = Value::Array(temp);
        return Some(BUILTINS[index].entry.call(&call_args, ctx));
    }
    if !ctx.heap.array_attrs_is_empty()
        && reads_array_arguments(index)
        && let Some(position) = args.iter().enumerate().position(|(at, arg)| list_position(index, at) && matches!(arg, Value::Array(array) if ctx.heap.array_has_accessors(*array)))
        && let Value::Array(array) = args[position]
    {
        let (method, mut call_args, receiver) = (index as u32, args.to_vec(), ctx.heap.builtin_takes_receiver(index as u32));
        let step = read_accessor_array(array, 0, ctx.heap.array_len(array), None, Vec::new(), ctx.heap, Box::new(move |temp, _| {
            call_args[position] = temp;
            let this_arg = if receiver { call_args.remove(0) } else { Value::Undefined };
            NativeStep::Call { callee: Value::Builtin(method), this_arg, args: call_args, then: Box::new(|result, _| NativeStep::Done(result)) }
        }));
        return Some(native_call::run(step, ctx.heap));
    }
    if let Some(method) = lazy_method(index)
        && match args.first() {
            Some(Value::Array(array)) => !ctx.heap.array_attrs_is_empty() && ctx.heap.array_has_accessors(*array),
            Some(Value::Object(object)) => ctx.heap.chain_has_index_accessor(*object),
            _ => false,
        }
    {
        return Some(super::array_lazy::run(method, args, ctx));
    }
    if let Some(Value::Array(array)) = args.first()
        && !ctx.heap.array_attrs_is_empty()
        && ctx.heap.array_has_accessors(*array)
        && kind_of(index) == Some(Kind::Reads)
    {
        let array = *array;
        let method = index as u32;
        let rest = args[1..].to_vec();
        let skip = (BUILTINS[index].name == "with").then(|| {
            let length = ctx.heap.array_len(array) as f64;
            let relative = args.get(1).map(to_number).filter(|n| !n.is_nan()).unwrap_or(0.0).trunc();
            if relative < 0.0 { length + relative } else { relative }
        });
        let step = read_accessor_array(array, 0, ctx.heap.array_len(array), skip, Vec::new(), ctx.heap, Box::new(move |temp, _| NativeStep::Call {
            callee: Value::Builtin(method),
            this_arg: temp,
            args: rest,
            then: Box::new(|result, _| NativeStep::Done(result)),
        }));
        return Some(native_call::run(step, ctx.heap));
    }
    let Some(Value::Object(object)) = args.first() else { return None };
    let kind = kind_of(index)?;
    let object = *object;
    if walks_in_place(index) && !ctx.heap.chain_has_index_accessor(object) {
        return None;
    }
    Some(run(index, object, kind, args, ctx))
}

fn run(index: usize, object: usize, kind: Kind, args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let heap: &mut Heap = ctx.heap;
    if kind == Kind::Reads {
        // Read the elements through the property protocol (getters included), then
        // run the same method on a temporary array: the continuation is a call to it.
        let method = index as u32;
        let rest = args[1..].to_vec();
        let step = read_array_like(
            object,
            heap,
            Box::new(move |values, heap| {
                let temp = match values {
                    Value::Array(id) => id,
                    _ => heap.alloc_array(),
                };
                NativeStep::Call {
                    callee: Value::Builtin(method),
                    this_arg: Value::Array(temp),
                    args: rest,
                    then: Box::new(|result, _| NativeStep::Done(result)),
                }
            }),
        );
        return native_call::run(step, heap);
    }
    let length = to_number(&heap.get_prop(object, "length"));
    let length = if length.is_finite() && length > 0.0 { length.trunc() as usize } else { 0 };
    if length > MAX_LENGTH {
        return Err(BuiltinError::Throw(error::range_error(&[Value::String(JsStr::from("array-like object is too long".to_string()))], heap)));
    }
    let values: Vec<Value> = (0..length).map(|i| heap.get_prop(object, &i.to_string())).collect();
    let temp = heap.alloc_array();
    heap.array_splice(temp, values.clone());
    let mut call_args = args.to_vec();
    call_args[0] = Value::Array(temp);
    let result = BUILTINS[index].entry.call(&call_args, ctx)?;
    let heap: &mut Heap = ctx.heap;
    let after = heap.array_elements(temp).map(<[Value]>::to_vec).unwrap_or_default();
    for (i, value) in after.iter().enumerate() {
        // An element the method left alone may be inherited: it does not become an own one.
        if values.get(i) == Some(value) {
            continue;
        }
        heap.set_prop(object, &i.to_string(), value.clone());
    }
    for i in after.len()..length {
        heap.delete_prop(object, &i.to_string());
    }
    if matches!(BUILTINS[index].name, "push" | "pop" | "shift" | "unshift" | "splice") {
        if heap.typed_view(object).is_some() {
            return Err(BuiltinError::Throw(error::type_error(&[Value::String(JsStr::from("Cannot set property length of a typed array".to_string()))], heap)));
        }
        heap.set_prop(object, "length", i32::try_from(after.len()).map(Value::Int).unwrap_or(Value::Number(after.len() as f64)));
    }
    // Methods that return their receiver return the array-like itself.
    Ok(if result == Value::Array(temp) { Value::Object(object) } else { result })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn array_methods_leave_length_of_typed_array_to_its_buffer() {
        let result = crate::driver::Driver::run(
            "function main() { var b = new ArrayBuffer(4, { maxByteLength: 8 }), a = new Uint8Array(b), P = Array.prototype, thrown = 0; P.fill.call(a, 1); P.reverse.call(a); P.copyWithin.call(a, 0, 1); for (var m of ['push', 'pop', 'shift', 'unshift', 'splice']) try { P[m].call(a, 0, 1); } catch (e) { if (e instanceof TypeError) thrown++; } b.resize(6); return Object.getOwnPropertyNames(a).length * 100 + a.length * 10 + thrown; }",
        )
        .expect("run");
        assert_eq!(result, 665);
    }

    #[test]
    fn spread_of_tracking_view_follows_its_buffer() {
        let result = crate::driver::Driver::run(
            "function main() { var b = new ArrayBuffer(4, { maxByteLength: 8 }), a = new Uint8Array(b, 1); var before = [...a].length; b.resize(8); return before * 10 + [...a].length; }",
        )
        .expect("run");
        assert_eq!(result, 37);
    }

    #[test]
    fn an_index_accessor_on_the_chain_is_found() {
        let mut heap = Heap::new();
        let parent = heap.alloc_object();
        let child = heap.alloc_object_with_prototype(Some(parent));
        assert!(!heap.chain_has_index_accessor(child));
        heap.define_js_accessor(parent, "name", Some(Value::Int(1)), None);
        assert!(!heap.chain_has_index_accessor(child));
        heap.define_js_accessor(parent, "0", Some(Value::Int(1)), None);
        assert!(heap.chain_has_index_accessor(child));
    }

    #[test]
    fn a_callback_method_is_read_in_place() {
        let id = BUILTINS.iter().position(|def| def.category == "Array" && def.name == "map").unwrap();
        assert!(walks_in_place(id));
        let id = BUILTINS.iter().position(|def| def.category == "Array" && def.name == "slice").unwrap();
        assert!(!walks_in_place(id));
    }
}
