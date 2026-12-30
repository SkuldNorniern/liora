use crate::runtime::JsStr;
use super::native_call::{self, NativeStep};
use super::{BuiltinContext, BuiltinError, is_callable_value};
use crate::runtime::{Heap, Value};

fn iterator_constructor_id(ctx: &BuiltinContext) -> Option<usize> {
    let iterator_ctor = ctx.heap.intrinsic("Iterator");
    let Value::Object(iterator_ctor_id) = iterator_ctor else {
        return None;
    };
    Some(iterator_ctor_id)
}

fn iterator_prototype_id(ctx: &BuiltinContext) -> Option<usize> {
    let iterator_ctor_id = iterator_constructor_id(ctx)?;
    let Value::Object(iterator_proto_id) = ctx.heap.get_prop(iterator_ctor_id, "prototype") else {
        return None;
    };
    Some(iterator_proto_id)
}

fn iterator_result_object(ctx: &mut BuiltinContext, value: Value, done: bool) -> Value {
    let result_id = ctx.heap.alloc_object();
    ctx.heap.set_prop(result_id, "value", value);
    ctx.heap.set_prop(result_id, "done", Value::Bool(done));
    Value::Object(result_id)
}

pub fn prototype_iterator(
    args: &[Value],
    _ctx: &mut BuiltinContext,
) -> Result<Value, BuiltinError> {
    Ok(args.first().cloned().unwrap_or(Value::Undefined))
}

pub fn prototype_dispose(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let this_value = args.first().cloned().unwrap_or(Value::Undefined);
    let object_id = match this_value {
        Value::Object(id) => id,
        _ => return Ok(Value::Undefined),
    };

    let return_method = ctx.heap.get_prop(object_id, "return");
    if matches!(return_method, Value::Undefined) {
        return Ok(Value::Undefined);
    }
    if !super::is_callable_value(&return_method, ctx.heap) {
        return Err(BuiltinError::Throw(Value::String(
            JsStr::from("TypeError: iterator.return is not callable".to_string(),
        ))));
    }

    Err(BuiltinError::Invoke {
        callee: return_method,
        this_arg: Value::Object(object_id),
        args: Vec::new(),
        new_object: None,
    })
}

pub fn prototype_to_string_tag_get(
    _args: &[Value],
    _ctx: &mut BuiltinContext,
) -> Result<Value, BuiltinError> {
    Ok(Value::String(JsStr::from("Iterator".to_string())))
}

pub fn prototype_to_string_tag_set(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    ignoring_prototype_set("Symbol.toStringTag", args, ctx)
}

pub fn prototype_constructor_get(_args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    Ok(ctx.heap.intrinsic("Iterator"))
}

pub fn prototype_constructor_set(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    ignoring_prototype_set("constructor", args, ctx)
}

/// SetterThatIgnoresPrototypeProperties for the `Iterator.prototype` accessors.
fn ignoring_prototype_set(key: &str, args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let value = args.get(1).cloned().unwrap_or(Value::Undefined);
    let Some(Value::Object(this)) = args.first().cloned().filter(super::native_call::is_object) else {
        return Err(BuiltinError::Throw(super::error::type_error(&[Value::String(JsStr::from(format!("Iterator.prototype.{key} setter called on non-object")))], ctx.heap)));
    };
    if iterator_prototype_id(ctx) == Some(this) {
        return Err(BuiltinError::Throw(super::error::type_error(&[Value::String(JsStr::from(format!("cannot assign {key} on Iterator.prototype")))], ctx.heap)));
    }
    if ctx.heap.object_has_own_property(this, key) {
        ctx.heap.set_prop(this, key, value);
    } else {
        let all = crate::runtime::heap::property_map::attr::WRITABLE | crate::runtime::heap::property_map::attr::ENUMERABLE | crate::runtime::heap::property_map::attr::CONFIGURABLE;
        ctx.heap.define_own_data(this, key, value, all);
    }
    Ok(Value::Undefined)
}

/// The built-in iterator objects, by the prototype each has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IteratorKind {
    Array,
    String,
    Map,
    Set,
    RegExpString,
}

impl IteratorKind {
    /// Each kind with its `Symbol.toStringTag` and its `next`, in declaration order.
    pub(crate) const ALL: [(&'static str, &'static str); 5] = [
        ("Array Iterator", "arrayNext"),
        ("String Iterator", "stringNext"),
        ("Map Iterator", "mapNext"),
        ("Set Iterator", "setNext"),
        ("RegExp String Iterator", "regExpStringNext"),
    ];
}

/// What a built-in iterator walks.
#[derive(Debug, Clone)]
pub(crate) enum Walk {
    /// An array, typed array or array-like value, by index.
    Indexed(Value),
    /// A string, by byte offset.
    Text(JsStr),
    Map(usize),
    Set(usize),
    /// Values made beforehand, by index into the array holding them.
    Ready(usize),
    /// The matches of a RegExp over a string, found as `next` asks.
    Matches { matcher: usize, text: JsStr, global: bool, unicode: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Yields {
    Keys,
    Values,
    Entries,
}

/// The state of a built-in iterator, kept beside its object where script cannot reach it.
#[derive(Debug, Clone)]
pub(crate) struct BuiltinIterator {
    kind: IteratorKind,
    /// `None` once the iterator is done; it stays done.
    pub(crate) walk: Option<Walk>,
    at: usize,
    yields: Yields,
    /// Made for one loop, which alone has it: no script has been given it, and nothing is
    /// cached about it.
    owned: bool,
}

pub(crate) fn make(kind: IteratorKind, walk: Walk, yields: Yields, heap: &mut Heap) -> Value {
    let id = heap.alloc_object_with_prototype(heap.iterator_prototype(kind));
    heap.iterator_epoch += 1;
    heap.iterators.insert(id, Box::new(BuiltinIterator { kind, walk: Some(walk), at: 0, yields, owned: false }));
    Value::Object(id)
}

fn index_value(index: usize) -> Value {
    i32::try_from(index).map(Value::Int).unwrap_or(Value::Number(index as f64))
}

fn pair(a: Value, b: Value, heap: &mut Heap) -> Value {
    let id = heap.alloc_array();
    heap.array_splice(id, vec![a, b]);
    Value::Array(id)
}

fn result(value: Value, done: bool, heap: &mut Heap) -> Value {
    let id = heap.alloc_object();
    heap.set_prop(id, "value", value);
    heap.set_prop(id, "done", Value::Bool(done));
    Value::Object(id)
}

/// The next result of the built-in iterator `args[0]`, which must be of `kind`.
fn step(args: &[Value], kind: IteratorKind, ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let heap: &mut Heap = ctx.heap;
    let state = match args.first() {
        Some(Value::Object(id)) => heap.iterators.get(id).filter(|state| state.kind == kind).cloned().map(|state| (*id, state)),
        _ => None,
    };
    let Some((id, state)) = state else {
        let text = format!("next method called on incompatible receiver, {} required", IteratorKind::ALL[kind as usize].0);
        return Err(BuiltinError::Throw(super::error::type_error(&[Value::String(text.into())], heap)));
    };
    let Some(walk) = state.walk else { return Ok(result(Value::Undefined, true, heap)) };
    if let Walk::Matches { matcher, text, global, unicode } = walk {
        return step_matches(id, matcher, text, global, unicode, heap);
    }
    let (at, yields) = (state.at, state.yields);
    let mut next_at = at + 1;
    let found = match &walk {
        Walk::Indexed(Value::Array(array)) if yields != Yields::Keys && at < heap.array_len(*array) && heap.array_accessor(*array, at).is_some() => {
            return step_array_accessor(id, *array, at, yields, heap);
        }
        Walk::Indexed(Value::Array(array)) => (at < heap.array_len(*array)).then(|| shaped(yields, at, |heap| heap.get_array_prop(*array, &at.to_string()), heap)),
        Walk::Indexed(Value::Object(object)) => match heap.typed_view(*object) {
            Some(view) => match heap.typed_length_checked(view) {
                Some(length) => (at < length).then(|| shaped(yields, at, |heap| heap.typed_get(view, at), heap)),
                None => return Err(BuiltinError::Throw(super::error::type_error(&[Value::String("the typed array's buffer is detached or out of bounds".into())], heap))),
            },
            None => return step_array_like(id, *object, at, yields, heap),
        },
        Walk::Indexed(value) => {
            let length = super::to_number(&crate::vm::props::resolve_get_prop(value, "length", None, heap));
            ((at as f64) < length).then(|| shaped(yields, at, |heap| crate::vm::props::resolve_get_prop(value, &at.to_string(), None, heap), heap))
        }
        Walk::Text(text) => text.code_point_text_at_byte(at).map(|(character, after)| {
            next_at = after;
            Value::String(character)
        }),
        Walk::Map(map) => heap.map_table(*map).and_then(|t| t.next_from(at)).map(|(found, k, v)| (found, k.clone(), v.clone())).map(|(found, key, value)| {
            next_at = found + 1;
            match yields {
                Yields::Keys => key,
                Yields::Values => value,
                Yields::Entries => pair(key, value, heap),
            }
        }),
        Walk::Set(set) => heap.set_table(*set).and_then(|t| t.next_from(at)).map(|(found, k, _)| (found, k.clone())).map(|(found, key)| {
            next_at = found + 1;
            if yields == Yields::Entries { pair(key.clone(), key, heap) } else { key }
        }),
        Walk::Ready(array) => heap.array_elements(*array).and_then(|values| values.get(at).cloned()),
        Walk::Matches { .. } => None,
    };
    advance(id, found.is_some().then_some(next_at), heap);
    let done = found.is_none();
    Ok(result(found.unwrap_or(Value::Undefined), done, heap))
}

/// Whether `next` is the built-in `next` of the array, map, set or string iterators.
pub(crate) fn is_native_next(next: &Value) -> bool {
    thread_local! {
        static IDS: [Option<u32>; 5] = IteratorKind::ALL.map(|(_, name)| super::resolve("Iterator", name));
    }
    matches!(next, Value::Builtin(id) if IDS.with(|ids| ids.contains(&Some(*id))))
}

/// The next value of a built-in iterator over an array, map or set that still has its `next`.
/// `None`, with nothing changed, for any other and at the end.
pub(crate) fn quick_step(iterator: &Value, heap: &mut Heap) -> Option<Value> {
    let Value::Object(id) = iterator else { return None };
    let state = heap.iterators.get(id)?;
    let (at, yields, kind) = (state.at, state.yields, state.kind);
    let (next_at, first, second) = match state.walk.as_ref()? {
        Walk::Indexed(Value::Array(array)) => {
            let element = heap.plain_elements(*array)?.get(at)?;
            (at + 1, index_value(at), element.clone())
        }
        Walk::Ready(array) => (at + 1, Value::Undefined, heap.plain_elements(*array)?.get(at)?.clone()),
        Walk::Map(map) => heap.map_table(*map)?.next_from(at).map(|(found, key, value)| (found + 1, key.clone(), value.clone()))?,
        Walk::Set(set) => heap.set_table(*set)?.next_from(at).map(|(found, key, _)| (found + 1, key.clone(), key.clone()))?,
        _ => return None,
    };
    if !next_is_intrinsic(iterator, kind, heap) {
        return None;
    }
    if let Some(state) = heap.iterators.get_mut(id) {
        state.at = next_at;
    }
    Some(match yields {
        Yields::Keys => first,
        Yields::Values => second,
        Yields::Entries => pair(first, second, heap),
    })
}

fn array_values_id() -> u32 {
    static ID: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *ID.get_or_init(|| super::resolve("Array", "values").unwrap_or(u32::MAX))
}

/// The array iterator one loop in compiled code stepped last. It holds while the epochs stay.
#[derive(Default)]
#[repr(C)]
pub(crate) struct StepSite {
    pub iterator: usize,
    pub iterators: u64,
    pub chain: u64,
    pub all: u64,
    /// The epoch of the key `next`, and where it is.
    pub next: u64,
    pub next_at: usize,
    /// Where the iterator keeps its index.
    pub at: usize,
    pub array: usize,
}

/// Remembers the iterator just stepped, when it gives the elements of an array.
pub(crate) fn note_step(iterator: &Value, heap: &Heap, site: &mut StepSite) {
    let Value::Object(id) = iterator else { return };
    let Some(state) = heap.iterators.get(id) else { return };
    let (Some(Walk::Indexed(Value::Array(array))), Yields::Values) = (&state.walk, state.yields) else { return };
    let (next, all) = heap.prop_epochs_for_hash(crate::runtime::heap::prop_key_hash("next"));
    *site = StepSite { iterator: *id, iterators: heap.iterator_epoch, chain: heap.chain_epoch, all, next, next_at: heap.prop_epoch_place("next"), at: &raw const state.at as usize, array: *array };
}

/// Whether calling `next` on the iterator runs the built-in one and nothing else.
fn next_is_intrinsic(iterator: &Value, kind: IteratorKind, heap: &Heap) -> bool {
    thread_local! {
        static NEXT: (JsStr, [Option<u32>; 5]) =
            (crate::runtime::heap::shapes::name("next"), IteratorKind::ALL.map(|(_, name)| super::resolve("Iterator", name)));
    }
    let Value::Object(id) = iterator else { return false };
    let now = heap.bare_prototype(*id).map(|prototype| {
        let (bucket, all) = heap.prop_epochs_for_hash(crate::runtime::heap::prop_key_hash("next"));
        [prototype, heap.chain_epoch, bucket, all]
    });
    if now.is_some() && heap.known_next[kind as usize].get() == now {
        return true;
    }
    let is = NEXT.with(|(name, ids)| matches!(heap.quick_method(iterator, name), Some(Value::Builtin(found)) if Some(found) == ids[kind as usize]));
    if is {
        heap.known_next[kind as usize].set(now);
    }
    is
}

fn shaped(yields: Yields, at: usize, element: impl FnOnce(&mut Heap) -> Value, heap: &mut Heap) -> Value {
    match yields {
        Yields::Keys => index_value(at),
        Yields::Values => element(heap),
        Yields::Entries => {
            let value = element(heap);
            pair(index_value(at), value, heap)
        }
    }
}

/// Moves the iterator `id` to `at`, or ends it.
fn advance(id: usize, at: Option<usize>, heap: &mut Heap) {
    if let Some(state) = heap.iterators.get_mut(&id) {
        match at {
            Some(at) => state.at = at,
            None => {
                state.walk = None;
                heap.iterator_epoch += 1;
            }
        }
    }
}

/// A step of a `matchAll` iterator: native while the RegExp and its prototype are untouched,
/// the specification's own steps once script changed either.
/// `matchIterator(matcher, text, global, unicode)`: the iterator of `matchAll`. The matcher may be any object.
pub(crate) fn matches(args: &[Value], heap: &mut Heap) -> Value {
    let [Value::Object(matcher), Value::String(text), Value::Bool(global), Value::Bool(unicode)] = args else { return Value::Undefined };
    make(IteratorKind::RegExpString, Walk::Matches { matcher: *matcher, text: text.clone(), global: *global, unicode: *unicode }, Yields::Values, heap)
}

fn step_matches(id: usize, matcher: usize, text: JsStr, global: bool, unicode: bool, heap: &mut Heap) -> Result<Value, BuiltinError> {
    if super::generic::is_plain_regexp(matcher, false, heap) {
        let found = super::regexp_ops::match_next(matcher, &text, global, unicode, heap)?;
        if found.is_none() || !global {
            advance(id, None, heap);
        }
        let done = found.is_none();
        return Ok(result(found.unwrap_or(Value::Undefined), done, heap));
    }
    let Some(callee) = heap.generic_builtin("matchNext") else { return Ok(result(Value::Undefined, true, heap)) };
    let step = NativeStep::Call {
        callee,
        this_arg: Value::Undefined,
        args: vec![Value::Object(matcher), Value::String(text), Value::Bool(global), Value::Bool(unicode)],
        then: Box::new(move |found, heap| {
            let done = matches!(&found, Value::Object(object) if heap.get_prop(*object, "done") == Value::Bool(true));
            if done || !global {
                advance(id, None, heap);
            }
            NativeStep::Done(found)
        }),
    };
    native_call::run(step, heap)
}

/// A step over an array whose element `at` is an accessor.
fn step_array_accessor(id: usize, array: usize, at: usize, yields: Yields, heap: &mut Heap) -> Result<Value, BuiltinError> {
    advance(id, Some(at + 1), heap);
    let finish = move |value: Value, heap: &mut Heap| {
        let value = if yields == Yields::Entries { pair(index_value(at), value, heap) } else { value };
        NativeStep::Done(result(value, false, heap))
    };
    let step = match heap.array_accessor(array, at) {
        Some((getter, _)) if !matches!(getter, Value::Undefined) => NativeStep::Call { callee: getter, this_arg: Value::Array(array), args: Vec::new(), then: Box::new(finish) },
        _ => finish(Value::Undefined, heap),
    };
    native_call::run(step, heap)
}

/// A step over an array-like object, whose `length` and elements may be getters.
fn step_array_like(id: usize, object: usize, at: usize, yields: Yields, heap: &mut Heap) -> Result<Value, BuiltinError> {
    use super::array_generic::read_value;
    let step = read_value(
        object,
        "length",
        heap,
        Box::new(move |length, heap| {
            native_call::to_primitive(
                length,
                native_call::Hint::Number,
                heap,
                Box::new(move |length, heap| {
                    let more = (at as f64) < super::to_number(&length);
                    advance(id, more.then_some(at + 1), heap);
                    if !more {
                        return NativeStep::Done(result(Value::Undefined, true, heap));
                    }
                    if yields == Yields::Keys {
                        return NativeStep::Done(result(index_value(at), false, heap));
                    }
                    read_value(
                        object,
                        &at.to_string(),
                        heap,
                        Box::new(move |value, heap| {
                            let value = if yields == Yields::Entries { pair(index_value(at), value, heap) } else { value };
                            NativeStep::Done(result(value, false, heap))
                        }),
                    )
                }),
            )
        }),
    );
    native_call::run(step, heap)
}

fn over_array(args: &[Value], yields: Yields, ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    match args.first() {
        None | Some(Value::Undefined | Value::Null) => {
            Err(BuiltinError::Throw(super::error::type_error(&[Value::String("Cannot convert undefined or null to object".into())], ctx.heap)))
        }
        Some(value) => Ok(make(IteratorKind::Array, Walk::Indexed(value.clone()), yields, ctx.heap)),
    }
}

pub fn array_values(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    over_array(args, Yields::Values, ctx)
}

pub fn array_keys(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    over_array(args, Yields::Keys, ctx)
}

pub fn array_entries(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    over_array(args, Yields::Entries, ctx)
}

fn over_collection(args: &[Value], map: bool, yields: Yields, ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let weak = args.first().is_some_and(|value| ctx.heap.is_weak_collection(value));
    match args.first() {
        Some(Value::Map(id)) if map && !weak => Ok(make(IteratorKind::Map, Walk::Map(*id), yields, ctx.heap)),
        Some(Value::Set(id)) if !map && !weak => Ok(make(IteratorKind::Set, Walk::Set(*id), yields, ctx.heap)),
        _ => {
            let text = format!("{} iterator method called on incompatible receiver", if map { "Map" } else { "Set" });
            Err(BuiltinError::Throw(super::error::type_error(&[Value::String(text.into())], ctx.heap)))
        }
    }
}

pub fn map_entries(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    over_collection(args, true, Yields::Entries, ctx)
}

pub fn map_values(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    over_collection(args, true, Yields::Values, ctx)
}

pub fn map_keys(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    over_collection(args, true, Yields::Keys, ctx)
}

pub fn set_entries(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    over_collection(args, false, Yields::Entries, ctx)
}

pub fn set_values(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    over_collection(args, false, Yields::Values, ctx)
}

pub fn set_keys(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    set_values(args, ctx)
}

/// The result of an inner iterator step in `yield*`: it must be an object.
pub fn check_result(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    let primitive = matches!(
        value,
        Value::Undefined | Value::Null | Value::Bool(_) | Value::Int(_) | Value::Number(_) | Value::BigInt(_) | Value::String(_) | Value::Symbol(_)
    );
    if primitive {
        return Err(BuiltinError::Throw(super::error::type_error(
            &[Value::String(JsStr::from("iterator result is not an object".to_string()))],
            ctx.heap,
        )));
    }
    Ok(value)
}

fn type_error_text(heap: &mut Heap, text: &str) -> Value {
    super::error::type_error(&[Value::String(JsStr::from(text.to_string()))], heap)
}

/// `GetIterator(value, async)`: the object's `Symbol.asyncIterator` method, else its
/// ordinary iterator, whose results the loop awaits.
pub fn get_async_iterator(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    if matches!(value, Value::Undefined | Value::Null | Value::Generator(_) | Value::String(_)) {
        return get_iterator(args, ctx);
    }
    let method = crate::vm::props::resolve_get_prop(&value, "Symbol.asyncIterator", None, ctx.heap);
    if matches!(method, Value::Undefined | Value::Null) {
        return get_iterator(args, ctx);
    }
    if !is_callable_value(&method, ctx.heap) {
        return Err(BuiltinError::Throw(type_error_text(ctx.heap, "Symbol.asyncIterator is not a function")));
    }
    let step = NativeStep::call_with(method, value, Vec::new(), Vec::new(), |_, iterator, heap| match iterator {
        Value::Object(_) | Value::Generator(_) => NativeStep::Done(iterator),
        _ => NativeStep::Throw(type_error_text(heap, "Result of the Symbol.asyncIterator method is not an object")),
    });
    native_call::run(step, ctx.heap)
}

fn iterator_checked(_: Vec<Value>, iterator: Value, heap: &mut Heap) -> NativeStep {
    match iterator {
        Value::Object(_) | Value::Generator(_) => NativeStep::Done(iterator),
        _ => NativeStep::Throw(type_error_text(heap, "Result of the Symbol.iterator method is not an object")),
    }
}

/// An iterator's own iterator method: returns its receiver.
pub fn receiver(args: &[Value], _heap: &mut crate::runtime::Heap) -> Value {
    args.first().cloned().unwrap_or(Value::Undefined)
}

/// The TypeError for a value that has no iterator; the second argument, the text of the
/// iterated expression, names it when there is one.
fn not_iterable(heap: &mut Heap, args: &[Value], fallback: String) -> BuiltinError {
    let text = match args.get(1) {
        Some(Value::String(name)) => format!("{name} is not iterable"),
        _ => fallback.strip_prefix("TypeError: ").map(str::to_string).unwrap_or(fallback),
    };
    BuiltinError::Throw(type_error_text(heap, &text))
}

/// `GetIterator(value)`. The optional second argument is the source text of the
/// iterated expression (`e.searchParams`), which names it in the TypeError.
pub fn get_iterator(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let val = args.first().cloned().unwrap_or(Value::Undefined);
    if let Some(callee) = super::generic::proxy_iterate(&val, ctx.heap) {
        return Err(BuiltinError::Invoke { callee, this_arg: val, args: Vec::new(), new_object: None });
    }
    match val {
        Value::Generator(_) => Ok(val),
        // An array whose `Symbol.iterator` is not the builtin iterates through
        // that method, a script call whose result is the iterator.
        Value::Array(arr_id) if !ctx.heap.array_iterates_with_builtin(arr_id, array_values_id()) => {
            let step = native_call::get_with(val.clone(), "Symbol.iterator", ctx.heap, vec![val], iterator_from_method, thrown);
            native_call::run(step, ctx.heap)
        }
        Value::Array(_) => Ok(make(IteratorKind::Array, Walk::Indexed(val), Yields::Values, ctx.heap)),
        Value::String(text) => Ok(make(IteratorKind::String, Walk::Text(text), Yields::Values, ctx.heap)),
        Value::Map(id) => Ok(make(IteratorKind::Map, Walk::Map(id), Yields::Entries, ctx.heap)),
        Value::Set(id) => Ok(make(IteratorKind::Set, Walk::Set(id), Yields::Values, ctx.heap)),
        Value::Object(obj_id) => {
            if let Some(getter) = native_call::getter_of(&val, "Symbol.iterator", ctx.heap) {
                let step = NativeStep::try_with(getter, val.clone(), Vec::new(), vec![val], iterator_from_method, thrown);
                return native_call::run(step, ctx.heap);
            }
            let iterator_method = ctx.heap.get_prop(obj_id, "Symbol.iterator");
            if !matches!(iterator_method, Value::Undefined | Value::Null) {
                if !super::is_callable_value(&iterator_method, ctx.heap) {
                    return Err(not_iterable(ctx.heap, args, "TypeError: object is not iterable".to_string()));
                }
                // `GetIterator`: call `obj[Symbol.iterator]()`; it must return an object.
                let step = NativeStep::call_with(iterator_method, Value::Object(obj_id), Vec::new(), Vec::new(), iterator_checked);
                return super::native_call::run(step, ctx.heap);
            }
            let next_method = ctx.heap.get_prop(obj_id, "next");
            if !super::is_callable_value(&next_method, ctx.heap) {
                return Err(not_iterable(ctx.heap, args, "TypeError: object is not iterable".to_string()));
            }
            Ok(Value::Object(obj_id))
        }
        other => {
            if matches!(other, Value::Bool(_) | Value::Int(_) | Value::Number(_) | Value::BigInt(_) | Value::Symbol(_)) {
                let method = crate::vm::props::resolve_get_prop(&other, "Symbol.iterator", None, ctx.heap);
                if is_callable_value(&method, ctx.heap) {
                    let step = NativeStep::call_with(method, other, Vec::new(), Vec::new(), iterator_checked);
                    return native_call::run(step, ctx.heap);
                }
            }
            Err(not_iterable(ctx.heap, args, format!("{} is not iterable", other.type_name_for_error())))
        }
    }
}

fn thrown(_: Vec<Value>, error: Value, _: &mut Heap) -> NativeStep {
    NativeStep::Throw(error)
}

/// What an object's `Symbol.iterator` getter gave: the method that makes the iterator.
fn iterator_from_method(state: Vec<Value>, method: Value, heap: &mut Heap) -> NativeStep {
    let object = state.into_iter().next().unwrap_or(Value::Undefined);
    if matches!(method, Value::Undefined | Value::Null) {
        return match crate::vm::props::resolve_get_prop(&object, "next", None, heap) {
            next if is_callable_value(&next, heap) => NativeStep::Done(object),
            _ => NativeStep::Throw(type_error_text(heap, "object is not iterable")),
        };
    }
    if !is_callable_value(&method, heap) {
        return NativeStep::Throw(type_error_text(heap, "object is not iterable"));
    }
    NativeStep::call_with(method, object, Vec::new(), Vec::new(), iterator_checked)
}

/// `GetIterator(value, async)` for `yield*`, as the iterator and whether it is a
/// sync one whose results the caller has to await itself.
pub fn get_async_delegate(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    if matches!(value, Value::Undefined | Value::Null) {
        return Err(not_iterable(ctx.heap, args, "object is not iterable".to_string()));
    }
    let step = native_call::get_with(value.clone(), "Symbol.asyncIterator", ctx.heap, vec![value], after_async_method, thrown);
    native_call::run(step, ctx.heap)
}

fn after_async_method(state: Vec<Value>, method: Value, heap: &mut Heap) -> NativeStep {
    let value = state.into_iter().next().unwrap_or(Value::Undefined);
    if matches!(method, Value::Undefined | Value::Null) {
        return native_call::get_with(value.clone(), "Symbol.iterator", heap, vec![value], after_sync_method, thrown);
    }
    if !is_callable_value(&method, heap) {
        return NativeStep::Throw(type_error_text(heap, "Symbol.asyncIterator is not a function"));
    }
    NativeStep::call_with(method, value, Vec::new(), vec![Value::Bool(false)], delegate_made)
}

fn after_sync_method(state: Vec<Value>, method: Value, heap: &mut Heap) -> NativeStep {
    let value = state.into_iter().next().unwrap_or(Value::Undefined);
    if !is_callable_value(&method, heap) {
        return NativeStep::Throw(type_error_text(heap, "object is not iterable"));
    }
    NativeStep::call_with(method, value, Vec::new(), vec![Value::Bool(true)], delegate_made)
}

fn delegate_made(state: Vec<Value>, iterator: Value, heap: &mut Heap) -> NativeStep {
    if !matches!(iterator, Value::Object(_) | Value::Generator(_)) {
        return NativeStep::Throw(type_error_text(heap, "Result of the iterator method is not an object"));
    }
    let sync = state.into_iter().next().unwrap_or(Value::Bool(false));
    NativeStep::Done(Value::Array(heap.alloc_array_of(vec![iterator, sync])))
}

/// `GetIterator` for a `for-of` loop. The iterator that comes straight from a built-in array,
/// string, map or set is the loop's own until `finish` says otherwise.
pub fn get_loop_iterator(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let direct = match args.first() {
        Some(Value::Array(array)) => ctx.heap.array_iterates_with_builtin(*array, array_values_id()),
        Some(Value::String(_) | Value::Map(_) | Value::Set(_)) => true,
        _ => false,
    };
    let iterator = get_iterator(args, ctx)?;
    if direct
        && let Value::Object(id) = &iterator
        && let Some(state) = ctx.heap.iterators.get_mut(id)
    {
        state.owned = true;
    }
    Ok(iterator)
}

/// A loop's step: the next value of a built-in iterator, else `false` and `true` when it has
/// nothing left, or `false` and `false` when the loop must call `next` itself.
pub(crate) fn loop_step(iterator: &Value, heap: &mut Heap) -> (Value, bool) {
    match quick_step(iterator, heap) {
        Some(value) => (value, true),
        None => (Value::Bool(spent(iterator, heap)), false),
    }
}

/// Whether the built-in iterator has nothing left and its `next` would only say so. It is done
/// then, as that call would leave it, and the loop's own iterator is given back. Otherwise the
/// call may let script see the iterator, which is no longer the loop's alone.
fn spent(iterator: &Value, heap: &mut Heap) -> bool {
    let Value::Object(id) = iterator else { return false };
    let Some(state) = heap.iterators.get(id) else { return false };
    let (kind, at, owned) = (state.kind, state.at, state.owned);
    let done = match state.walk.as_ref() {
        None => true,
        Some(Walk::Indexed(Value::Array(array))) => at >= heap.array_len(*array),
        Some(Walk::Ready(array)) => heap.array_elements(*array).and_then(|values| values.get(at)).is_none(),
        Some(Walk::Map(map)) => heap.map_table(*map).and_then(|table| table.next_from(at)).is_none(),
        Some(Walk::Set(set)) => heap.set_table(*set).and_then(|table| table.next_from(at)).is_none(),
        Some(_) => false,
    };
    if !done || !next_is_intrinsic(iterator, kind, heap) {
        if let Some(state) = heap.iterators.get_mut(id) {
            state.owned = false;
        }
        return false;
    }
    advance(*id, None, heap);
    if owned {
        heap.iterator_epoch += 1;
        heap.iterators.remove(id);
        heap.release_object(*id);
    }
    true
}

/// Before a loop that ends early looks for the iterator's `return`: whether there is none to
/// call, and the iterator was the loop's own, which is given back. An iterator that is no
/// longer there needs nothing.
pub fn close(args: &[Value], heap: &mut Heap) -> Value {
    let id = match args.first() {
        None | Some(Value::Undefined) => return Value::Bool(true),
        Some(Value::Object(id)) => *id,
        Some(_) => return Value::Bool(false),
    };
    if !heap.iterators.get(&id).is_some_and(|state| state.owned) || !heap.lacks_on_chain(id, "return") {
        return Value::Bool(false);
    }
    heap.iterator_epoch += 1;
    heap.iterators.remove(&id);
    heap.release_object(id);
    Value::Bool(true)
}

pub fn array_next(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    step(args, IteratorKind::Array, ctx)
}

pub fn string_next(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    step(args, IteratorKind::String, ctx)
}

pub fn map_next(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    step(args, IteratorKind::Map, ctx)
}

pub fn set_next(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    step(args, IteratorKind::Set, ctx)
}

pub fn regexp_string_next(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    step(args, IteratorKind::RegExpString, ctx)
}

/// `Iterator` reached through `super()` from a subclass: the subclass
/// instance is already `this`, so there is nothing to build here.
/// `Iterator` is abstract: only `super()` and `Reflect.construct` with another `new.target` get here.
pub fn constructor(_args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let target = ctx.heap.collection_target.take();
    let direct = target.as_ref().is_none_or(|target| *target == ctx.heap.intrinsic("Iterator"));
    if !ctx.heap.constructing_builtin || direct {
        return Err(BuiltinError::Throw(type_error_text(ctx.heap, "Abstract class Iterator not directly constructable")));
    }
    Ok(Value::Undefined)
}

/// Whether destructuring may read `args[0]` by index: it is an array whose
/// `Symbol.iterator` is still the builtin `args[1]` (`Array.prototype.values`).
/// What `return()` gave back when the iterator is closed without a throw: it must be an object.
pub fn require_object(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    if native_call::is_object(&value) {
        return Ok(value);
    }
    Err(BuiltinError::Throw(type_error_text(ctx.heap, "The result of the iterator's return method is not an object")))
}

/// What an iterator's `next` gave a loop: it must be an object.
pub fn require_result(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    if native_call::is_object(&value) {
        return Ok(value);
    }
    Err(BuiltinError::Throw(type_error_text(ctx.heap, "iterator result is not an object")))
}

pub fn is_fast_array(args: &[Value], heap: &mut crate::runtime::heap::Heap) -> Value {
    let (Some(Value::Array(id)), Some(Value::Int(expected))) = (args.first(), args.get(1)) else {
        return Value::Bool(false);
    };
    Value::Bool(heap.array_iterates_with_builtin(*id, *expected as u32))
}

#[cfg(test)]
mod tests {
    use crate::realm::probe::{run, stressed};

    fn loops(body: &str, expected: &str, kept: bool) {
        let (printed, made) = run(&format!("let s = 0; for (let i = 0; i < 400; i++) {{ {body} }} return s;"));
        assert_eq!(printed, expected, "{body}");
        if !stressed() {
            assert!(if kept { made >= 100 } else { made < 100 }, "{made} objects made for {body}");
        }
    }

    #[test]
    fn a_loop_to_its_end_leaves_no_iterator() {
        loops("for (const v of [i, 1, 2]) s += v;", "81000", false);
        let (printed, made) = run("const set = new Set([1, 2]), map = new Map([[1, 2]]); let s = 0; for (let i = 0; i < 400; i++) { for (const v of set) s += v; for (const [k, v] of map) s += k + v; } return s;");
        assert_eq!(printed, "2400");
        assert!(made < 100 || stressed(), "{made}");
    }

    #[test]
    fn a_loop_left_early_leaves_no_iterator() {
        loops("for (const v of [1, 2, 3]) { if (v == 2) break; s += v; }", "400", false);
        loops("o: for (const a of [1, 2]) { for (const b of [3, 4]) { if (b == 4) continue o; s += a * b; } }", "3600", false);
        loops("try { for (const v of [1, 2]) { throw v; } } catch (e) { s += e; }", "400", false);
        let (printed, made) = run("function g(a) { for (const v of a) { if (v == 2) return v; } return 0; } let s = 0; for (let i = 0; i < 400; i++) s += g([1, 2]); return s;");
        assert_eq!(printed, "800");
        assert!(made < 400 || stressed(), "{made}");
    }

    #[test]
    fn spread_of_untouched_array_makes_no_iterator() {
        loops("const [x, y] = [i, 1]; const d = [...[i, 1, 2]]; s += d.length + x + y;", "81400", false);
    }

    #[test]
    fn spread_and_destructuring_call_patched_next() {
        let (printed, _) = run("const proto = Object.getPrototypeOf([][Symbol.iterator]()); const next = proto.next; let n = 0; proto.next = function () { n++; return next.call(this); }; const c = [1, 2, 3]; const d = [...c]; const e = Array.from(c); const [x, y] = c; proto.next = next; return n;");
        assert_eq!(printed, "10");
    }

    #[test]
    fn spread_reads_holes_through_prototype() {
        let (printed, _) = run("Array.prototype[1] = 'P'; const h = [0, , 2]; const out = [...h].join() + Array.from(h).join(); delete Array.prototype[1]; return out;");
        assert_eq!(printed, "0,P,20,P,2");
    }

    #[test]
    fn strict_length_store_throws_and_keeps_element() {
        let (printed, _) = run("'use strict'; const a = [1, 2, 3]; Object.defineProperty(a, 1, { value: 2, configurable: false }); try { a.length = 0; } catch (e) { return e.constructor.name + a.length; } return 'none';");
        assert_eq!(printed, "TypeError2");
    }

    #[test]
    fn what_script_may_hold_stays_on_the_heap() {
        loops("const it = [i].values(); for (const v of it) s += 1; if (it.next().done) s += 1;", "800", true);
        loops("const proto = Object.getPrototypeOf([][Symbol.iterator]()); const next = proto.next; let seen; proto.next = function () { seen = this; return next.call(this); }; for (const v of [1]) s += 1; proto.next = next; s += typeof seen.next === 'function';", "800", true);
        loops("Object.prototype.return = function () { held = this; return {}; }; var held; for (const v of [1, 2]) break; delete Object.prototype.return; s += held.next().value;", "800", true);
        loops("const real = [1, 2].values(); const a = [1, 2]; a[Symbol.iterator] = () => real; for (const v of a) break; s += real.next().value;", "800", true);
        loops("const it = Iterator.from([1, 2]); for (const v of it) break; s += it.next().value;", "800", true);
    }

    #[test]
    fn script_sees_the_same_after_a_loop_as_without_the_shortcut() {
        let (printed, _) = run("const proto = Object.getPrototypeOf([][Symbol.iterator]()); const next = proto.next; let n = 0; proto.next = function () { n++; return next.call(this); }; for (const v of [1, 2]) {} proto.next = next; return n;");
        assert_eq!(printed, "3");
        let (printed, _) = run("const a = [1, 2]; let s = 0; for (const v of a) { s += v; if (a.length < 4) a.push(v); } return s;");
        assert_eq!(printed, "6");
    }
}
