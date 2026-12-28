//! Builtins that call back into script (`sort` with a comparator,
//! `replace` with a function, `map` on a callback, ...) without re-entering
//! the interpreter. A builtin answers with [`NativeStep::Call`]: the VM calls
//! the function like any other call and hands its result to the `then`
//! continuation, which may ask for another call or finish.
use crate::runtime::JsStr;

use std::rc::Rc;

use super::BuiltinError;
use crate::runtime::{Heap, Value};

/// What a native continuation wants next.
pub enum NativeStep {
    /// The builtin's result.
    Done(Value),
    /// Throw this value from the builtin.
    Throw(Value),
    /// Call `callee` and continue with its result.
    Call {
        callee: Value,
        this_arg: Value,
        args: Vec<Value>,
        then: NativeThen,
    },
    /// Like `Call`, by a continuation that goes on where it is.
    Repeat {
        callee: Value,
        this_arg: Value,
        args: Vec<Value>,
        then: Box<dyn Turns>,
    },
    /// Call `callee`; continue with its result, or with `catch` given what
    /// it threw.
    Try {
        callee: Value,
        this_arg: Value,
        args: Vec<Value>,
        then: NativeThen,
        catch: NativeThen,
    },
    /// Call `callee`; continue with `then`, or with `catch` when it threw. Both get `state`, which
    /// is all they hold, so the collector may run while the call does.
    Frozen {
        callee: Value,
        this_arg: Value,
        args: Vec<Value>,
        state: Vec<Value>,
        then: Resume,
        catch: Option<Resume>,
    },
}

/// A continuation that cannot capture: everything it needs is in its state.
pub type Resume = fn(Vec<Value>, Value, &mut Heap) -> NativeStep;

/// One waiting continuation: what to do with a call's result, and with
/// what it throws when the call was a `Try`.
pub struct Link {
    pub then: Then,
    pub catch: Option<Catch>,
    pub state: Vec<Value>,
}

pub enum Catch {
    Once(NativeThen),
    Fixed(Resume),
}

impl Link {
    pub fn once(then: NativeThen, catch: Option<NativeThen>) -> Self {
        Self { then: Then::Once(then), catch: catch.map(Catch::Once), state: Vec::new() }
    }

    pub fn turns(then: Box<dyn Turns>) -> Self {
        Self { then: Then::Turns(then), catch: None, state: Vec::new() }
    }

    /// Continues with the call's result.
    #[inline]
    pub fn pass(self, result: Value, heap: &mut Heap) -> NativeStep {
        match self.then {
            Then::Once(then) => then(result, heap),
            Then::Turns(turns) => turns.turn(result, heap),
            Then::Fixed(then) => then(self.state, result, heap),
        }
    }

    /// Continues with what the call threw; the link must have a catch.
    pub fn recover(self, thrown: Value, heap: &mut Heap) -> NativeStep {
        match self.catch {
            Some(Catch::Once(catch)) => catch(thrown, heap),
            Some(Catch::Fixed(catch)) => catch(self.state, thrown, heap),
            None => NativeStep::Throw(thrown),
        }
    }

    /// Adds every value this link holds to `out`; false when it cannot tell.
    pub fn held(&self, out: &mut Vec<Value>) -> bool {
        if matches!(self.catch, Some(Catch::Once(_))) {
            return false;
        }
        out.extend(self.state.iter().cloned());
        match &self.then {
            Then::Turns(turns) => turns.held(out),
            Then::Fixed(_) => true,
            Then::Once(_) => false,
        }
    }
}

pub type NativeThen = Box<dyn FnOnce(Value, &mut Heap) -> NativeStep>;

/// A continuation that asks for call after call and goes on in the same place in memory.
pub trait Turns {
    fn turn(self: Box<Self>, result: Value, heap: &mut Heap) -> NativeStep;

    /// Adds every value this continuation holds to `out`; false when it cannot tell, which keeps
    /// the collector from running while it waits.
    fn held(&self, _out: &mut Vec<Value>) -> bool {
        false
    }

    /// Adds the maps and sets this continuation walks by position, which a collection must not
    /// compact.
    fn walks(&self, _out: &mut Vec<Value>) {}
}

/// A one-shot continuation that names the values its closure captured.
struct Held {
    values: Vec<Value>,
    then: NativeThen,
}

impl Turns for Held {
    fn turn(self: Box<Self>, result: Value, heap: &mut Heap) -> NativeStep {
        (self.then)(result, heap)
    }

    fn held(&self, out: &mut Vec<Value>) -> bool {
        out.extend(self.values.iter().cloned());
        true
    }
}

impl NativeStep {
    /// A call whose continuation captured exactly `held` (and no other value); the collector may
    /// run while it waits.
    pub fn call_held(callee: Value, this_arg: Value, args: Vec<Value>, held: Vec<Value>, then: NativeThen) -> Self {
        Self::Repeat { callee, this_arg, args, then: Box::new(Held { values: held, then }) }
    }
}

impl NativeStep {
    /// A call whose continuation is `then` given `state` and the result.
    pub fn call_with(callee: Value, this_arg: Value, args: Vec<Value>, state: Vec<Value>, then: Resume) -> Self {
        Self::Frozen { callee, this_arg, args, state, then, catch: None }
    }

    /// Like `call_with`, and `catch` runs when the call throws.
    pub fn try_with(callee: Value, this_arg: Value, args: Vec<Value>, state: Vec<Value>, then: Resume, catch: Resume) -> Self {
        Self::Frozen { callee, this_arg, args, state, then, catch: Some(catch) }
    }
}

pub enum Then {
    Once(NativeThen),
    Turns(Box<dyn Turns>),
    Fixed(Resume),
}

/// A continuation waiting on the heap for the VM to pick it up.
pub struct Parked(pub Link);

impl std::fmt::Debug for Parked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Parked")
    }
}

impl std::fmt::Debug for NativeStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Done(value) => f.debug_tuple("Done").field(value).finish(),
            Self::Throw(value) => f.debug_tuple("Throw").field(value).finish(),
            Self::Call { callee, .. } => f.debug_struct("Call").field("callee", callee).finish_non_exhaustive(),
            Self::Repeat { callee, .. } => f.debug_struct("Repeat").field("callee", callee).finish_non_exhaustive(),
            Self::Try { callee, .. } => f.debug_struct("Try").field("callee", callee).finish_non_exhaustive(),
            Self::Frozen { callee, .. } => f.debug_struct("Frozen").field("callee", callee).finish_non_exhaustive(),
        }
    }
}

impl NativeStep {
    /// The same step with a closure for a continuation, for code that has to wrap it; a collection
    /// waits while it does.
    pub fn opaque(self) -> Self {
        match self {
            Self::Frozen { callee, this_arg, args, state, then, catch: None } => {
                Self::Call { callee, this_arg, args, then: Box::new(move |result, heap| then(state, result, heap)) }
            }
            Self::Frozen { callee, this_arg, args, state, then, catch: Some(catch) } => {
                let kept = state.clone();
                Self::Try {
                    callee,
                    this_arg,
                    args,
                    then: Box::new(move |result, heap| then(state, result, heap)),
                    catch: Box::new(move |thrown, heap| catch(kept, thrown, heap)),
                }
            }
            other => other,
        }
    }

    /// The same steps, finishing with `value` when they succeed.
    pub fn with_result(self, value: Value) -> Self {
        match self {
            Self::Done(_) => Self::Done(value),
            Self::Call { callee, this_arg, args, then } => Self::Call {
                callee,
                this_arg,
                args,
                then: Box::new(move |result, heap| then(result, heap).with_result(value)),
            },
            Self::Repeat { callee, this_arg, args, then } => Self::Call {
                callee,
                this_arg,
                args,
                then: Box::new(move |result, heap| then.turn(result, heap).with_result(value)),
            },
            frozen @ Self::Frozen { .. } => frozen.opaque().with_result(value),
            other => other,
        }
    }
}

/// Turns a step into what a throwing builtin returns. A call is handed to
/// the VM as an invocation, with its continuation parked on the heap.
pub fn run(step: NativeStep, heap: &mut Heap) -> Result<Value, BuiltinError> {
    match step {
        NativeStep::Done(value) => Ok(value),
        NativeStep::Throw(value) => Err(BuiltinError::Throw(value)),
        NativeStep::Call { callee, this_arg, args, then } => {
            heap.park_native_then(Link::once(then, None));
            Err(BuiltinError::Invoke { callee, this_arg, args, new_object: None })
        }
        NativeStep::Repeat { callee, this_arg, args, then } => {
            heap.park_native_then(Link::turns(then));
            Err(BuiltinError::Invoke { callee, this_arg, args, new_object: None })
        }
        NativeStep::Try { callee, this_arg, args, then, catch } => {
            heap.park_native_then(Link::once(then, Some(catch)));
            Err(BuiltinError::Invoke { callee, this_arg, args, new_object: None })
        }
        NativeStep::Frozen { callee, this_arg, args, state, then, catch } => {
            heap.park_native_then(Link { then: Then::Fixed(then), catch: catch.map(Catch::Fixed), state });
            Err(BuiltinError::Invoke { callee, this_arg, args, new_object: None })
        }
    }
}

/// Calls `callee` once per index in `0..count`, in order. `args` builds each
/// call's arguments (none at all skips the index); `step` sees each result and returns false to stop early;
/// `finish` turns the state into the builtin's result.
pub struct Each<S> {
    pub callee: Value,
    pub this_arg: Value,
    pub count: usize,
    pub args: Rc<dyn Fn(&mut Heap, &S, usize) -> Vec<Value>>,
    pub step: Rc<dyn Fn(&mut Heap, &mut S, usize, Value) -> bool>,
    pub finish: Rc<dyn Fn(&mut Heap, S) -> Value>,
    /// Adds the values the closures and the state hold; `None` when that is not known.
    pub held: Option<Rc<dyn Fn(&S, &mut Vec<Value>)>>,
}

impl<S: 'static> Each<S> {
    pub fn start(self, state: S, heap: &mut Heap) -> NativeStep {
        Box::new(Walk { each: self, state, index: 0 }).next(heap)
    }
}

/// An [`Each`] on its way.
struct Walk<S> {
    each: Each<S>,
    state: S,
    index: usize,
}

impl<S: 'static> Walk<S> {
    fn next(mut self: Box<Self>, heap: &mut Heap) -> NativeStep {
        let args = loop {
            if self.index >= self.each.count {
                return self.end(heap);
            }
            let args = (self.each.args)(heap, &self.state, self.index);
            if !args.is_empty() {
                break args;
            }
            self.index += 1;
        };
        NativeStep::Repeat { callee: self.each.callee.clone(), this_arg: self.each.this_arg.clone(), args, then: self }
    }

    fn end(self: Box<Self>, heap: &mut Heap) -> NativeStep {
        let walk = *self;
        NativeStep::Done((walk.each.finish)(heap, walk.state))
    }
}

impl<S: 'static> Turns for Walk<S> {
    fn held(&self, out: &mut Vec<Value>) -> bool {
        let Some(held) = &self.each.held else { return false };
        out.push(self.each.callee.clone());
        out.push(self.each.this_arg.clone());
        held(&self.state, out);
        true
    }

    fn turn(mut self: Box<Self>, result: Value, heap: &mut Heap) -> NativeStep {
        let index = self.index;
        if !(self.each.step)(heap, &mut self.state, index, result) {
            return self.end(heap);
        }
        self.index += 1;
        self.next(heap)
    }
}

/// The hint `ToPrimitive` passes to `Symbol.toPrimitive`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Hint {
    Default,
    Number,
    String,
}

type ThenValue = Box<dyn FnOnce(Value, &mut Heap) -> NativeStep>;

/// Whether converting `value` to a primitive can run script: an object
/// whose `Symbol.toPrimitive`, `toString` or `valueOf` is not the default.
pub fn needs_to_primitive(value: &Value, heap: &Heap) -> bool {
    // Arrays, functions and dates convert through their (inherited) methods.
    let Value::Object(id) = value else { return is_object(value) };
    let default_to_string = super::resolve("Object", "toString");
    let default_value_of = super::resolve("Object", "valueOf");
    let is_default = |found: Value, default: Option<u16>| match found {
        Value::Undefined => true,
        Value::Builtin(id) => Some(id) == default,
        _ => false,
    };
    !matches!(heap.get_prop(*id, "Symbol.toPrimitive"), Value::Undefined)
        || !is_default(heap.get_prop(*id, "toString"), default_to_string)
        || !is_default(heap.get_prop(*id, "valueOf"), default_value_of)
        // The default `toString` reads the tag.
        || heap.object_has_property(*id, "Symbol.toStringTag")
        || super::internal::is_arguments_object(heap, *id)
}

/// `ToPrimitive(value, hint)`: `Symbol.toPrimitive`, else `valueOf` and
/// `toString` in the hint's order. Primitives pass straight through.
pub fn to_primitive(value: Value, hint: Hint, heap: &mut Heap, then: ThenValue) -> NativeStep {
    // A plain array of primitives converts through `Array.prototype.toString`, which joins it.
    if let Value::Array(id) = value
        && super::array::joins_natively(heap, id)
        && matches!(heap.get_array_prop(id, "toString"), Value::Builtin(found) if Some(found) == super::resolve("Array", "toString"))
        && heap.get_array_prop(id, "Symbol.toPrimitive") == Value::Undefined
    {
        let joined = super::array::join(&[value], heap);
        return then(joined, heap);
    }
    if !is_object(&value) {
        return then(value, heap);
    }
    let exotic = property(&value, "Symbol.toPrimitive", heap);
    if !matches!(exotic, Value::Undefined | Value::Null) {
        if !super::is_callable_value(&exotic, heap) {
            return NativeStep::Throw(super::error::type_error(&[Value::String(JsStr::from("Symbol.toPrimitive is not a function".to_string()))], heap));
        }
        let name = match hint {
            Hint::Default => "default",
            Hint::Number => "number",
            Hint::String => "string",
        };
        return NativeStep::Call {
            callee: exotic,
            this_arg: value,
            args: vec![Value::String(JsStr::from(name.to_string()))],
            then: Box::new(move |result, heap| {
                if is_object(&result) {
                    return NativeStep::Throw(super::error::type_error(&[Value::String(JsStr::from("Cannot convert object to primitive value".to_string()))], heap));
                }
                then(result, heap)
            }),
        };
    }
    // A date prefers its text unless a number is asked for.
    let text_first = hint == Hint::String || (hint == Hint::Default && matches!(value, Value::Date(_)));
    let order: &'static [&'static str] = if text_first { &["toString", "valueOf"] } else { &["valueOf", "toString"] };
    ordinary_to_primitive(value, order, heap, then)
}

/// `Date.prototype[Symbol.toPrimitive]`.
pub fn date_to_primitive(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, BuiltinError> {
    let hint = match args.get(1) {
        Some(Value::String(hint)) => hint.to_string(),
        _ => String::new(),
    };
    let order: &'static [&'static str] = match hint.as_str() {
        "string" | "default" => &["toString", "valueOf"],
        "number" => &["valueOf", "toString"],
        _ => return Err(BuiltinError::Throw(super::error::type_error(&[Value::String(JsStr::from("Invalid hint".to_string()))], ctx.heap))),
    };
    let receiver = args.first().cloned().unwrap_or(Value::Undefined);
    if !is_object(&receiver) {
        return Err(BuiltinError::Throw(super::error::type_error(&[Value::String(JsStr::from("Date.prototype[Symbol.toPrimitive] called on a non-object".to_string()))], ctx.heap)));
    }
    let step = ordinary_to_primitive(receiver, order, ctx.heap, Box::new(|value, _| NativeStep::Done(value)));
    run(step, ctx.heap)
}

/// Runs `builtin` with every object argument converted to a primitive, in order.
pub fn with_primitives_if_needed(args: &[Value], hint: Hint, builtin: fn(&[Value], &mut Heap) -> Value, heap: &mut Heap) -> Result<Value, BuiltinError> {
    if !args.iter().any(is_object) {
        return Ok(builtin(args, heap));
    }
    run(convert_from(args.to_vec(), 0, hint, builtin, heap), heap)
}

/// Runs `builtin` with the arguments at `positions` converted to numbers' primitives, in order.
pub fn with_numbers_at(args: &[Value], positions: &'static [usize], length_first: bool, builtin: fn(&[Value], &mut Heap) -> Value, heap: &mut Heap) -> Result<Value, BuiltinError> {
    let unusual = |value: &Value| is_object(value) || matches!(value, Value::Symbol(_) | Value::BigInt(_));
    let empty = length_first && matches!(args.first(), Some(Value::Array(id)) if heap.array_len(*id) == 0);
    if empty || !positions.iter().any(|&position| args.get(position).is_some_and(unusual)) {
        return Ok(builtin(args, heap));
    }
    run(numbers_from(args.to_vec(), positions, 0, builtin, heap), heap)
}

fn numbers_from(mut args: Vec<Value>, positions: &'static [usize], from: usize, builtin: fn(&[Value], &mut Heap) -> Value, heap: &mut Heap) -> NativeStep {
    let Some(slot) = (from..positions.len()).find(|&slot| positions[slot] < args.len() && (is_object(&args[positions[slot]]) || matches!(args[positions[slot]], Value::Symbol(_) | Value::BigInt(_)))) else {
        return NativeStep::Done(builtin(&args, heap));
    };
    let index = positions[slot];
    let value = args[index].clone();
    let after = move |primitive: Value, heap: &mut Heap| {
        if matches!(primitive, Value::Symbol(_) | Value::BigInt(_)) {
            return NativeStep::Throw(super::error::type_error(&[Value::String(JsStr::from("Cannot convert a Symbol or BigInt value to a number".to_string()))], heap));
        }
        args[index] = primitive;
        numbers_from(args, positions, slot + 1, builtin, heap)
    };
    if is_object(&value) {
        to_primitive(value, Hint::Number, heap, Box::new(after))
    } else {
        after(value, heap)
    }
}

fn convert_from(mut args: Vec<Value>, from: usize, hint: Hint, builtin: fn(&[Value], &mut Heap) -> Value, heap: &mut Heap) -> NativeStep {
    let Some(index) = (from..args.len()).find(|&i| needs_to_primitive(&args[i], heap)) else {
        return NativeStep::Done(builtin(&args, heap));
    };
    let value = args[index].clone();
    to_primitive(value, hint, heap, Box::new(move |primitive, heap| {
        args[index] = primitive;
        convert_from(args, index + 1, hint, builtin, heap)
    }))
}

fn property(value: &Value, key: &str, heap: &mut Heap) -> Value {
    match value {
        Value::Object(id) => heap.get_prop(*id, key),
        other => crate::vm::props::resolve_get_prop(other, key, None, heap),
    }
}

pub(super) fn is_object(value: &Value) -> bool {
    matches!(
        value,
        Value::Object(_)
            | Value::Array(_)
            | Value::Map(_)
            | Value::Set(_)
            | Value::Date(_)
            | Value::Promise(_)
            | Value::Generator(_)
            | Value::Function(_)
            | Value::DynamicFunction(_)
            | Value::Builtin(_)
            | Value::BoundBuiltin(..)
            | Value::BoundFunction(..)
    )
}

fn ordinary_to_primitive(value: Value, order: &'static [&'static str], heap: &mut Heap, then: ThenValue) -> NativeStep {
    let Some((name, rest)) = order.split_first() else {
        return NativeStep::Throw(super::error::type_error(&[Value::String(JsStr::from("Cannot convert object to primitive value".to_string()))], heap));
    };
    let method = property(&value, name, heap);
    if !super::is_callable_value(&method, heap) {
        return ordinary_to_primitive(value, rest, heap, then);
    }
    NativeStep::Call {
        callee: method,
        this_arg: value.clone(),
        args: Vec::new(),
        then: Box::new(move |result, heap| {
            if is_object(&result) { ordinary_to_primitive(value, rest, heap, then) } else { then(result, heap) }
        }),
    }
}

/// `ToPropertyKey`: `ToPrimitive` with the string hint, then the key text.
pub fn to_property_key(value: Value, heap: &mut Heap, then: Box<dyn FnOnce(String, &mut Heap) -> NativeStep>) -> NativeStep {
    to_primitive(value, Hint::String, heap, Box::new(move |primitive, heap| {
        let key = super::to_prop_key_with_heap(&primitive, heap);
        then(key, heap)
    }))
}

/// Runs the continuation of an iteration error: the iterable's own error
/// handling, such as a combinator rejecting its result.
pub type AbruptFn = Rc<dyn Fn(&mut Heap, Value) -> NativeStep>;
type EachFn = Rc<dyn Fn(&mut Heap, Value) -> Result<(), Value>>;
type FinishFn = Rc<dyn Fn(&mut Heap) -> Value>;

/// Walks any iterable (`for...of` semantics): arrays, strings, Maps, Sets
/// and typed arrays directly; other objects through `[Symbol.iterator]()`
/// and `next()`, which may be script. `each` sees every value and may
/// throw; `finish` makes the result once the iterable is done. A throw
/// from the iteration itself is thrown by the builtin.
pub fn for_each_value(
    iterable: Value,
    heap: &mut Heap,
    each: EachFn,
    finish: FinishFn,
) -> NativeStep {
    for_each_value_with(iterable, heap, each, finish, Rc::new(|_, thrown| NativeStep::Throw(thrown)))
}

/// `for_each_value` where an error from the iteration (`[Symbol.iterator]`,
/// `next`, `done`, `value`, `each`) is handed to `abrupt` instead of thrown.
pub fn for_each_value_with(
    iterable: Value,
    heap: &mut Heap,
    each: EachFn,
    finish: FinishFn,
    abrupt: AbruptFn,
) -> NativeStep {
    let direct: Option<Vec<Value>> = match &iterable {
        Value::Array(id) if heap.array_attrs_is_empty() || !heap.array_has_accessors(*id) => Some(heap.array_elements(*id).map(<[Value]>::to_vec).unwrap_or_default()),
        Value::String(text) => Some(text.chars().map(|c| Value::String(JsStr::from(c.to_string()))).collect()),
        Value::Set(id) => Some(heap.set_values(*id)),
        Value::Map(id) => Some(
            heap.map_table(*id)
                .map(|table| table.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<Vec<_>>())
                .unwrap_or_default()
                .into_iter()
                .map(|(k, v)| {
                    let pair = heap.alloc_array();
                    heap.array_splice(pair, vec![k, v]);
                    Value::Array(pair)
                })
                .collect(),
        ),
        Value::Object(id) => heap
            .typed_view(*id)
            .map(|view| (0..view.length).map(|i| heap.typed_get(view, i)).collect()),
        _ => None,
    };
    if let Some(values) = direct {
        for value in values {
            if let Err(thrown) = each(heap, value) {
                return abrupt(heap, thrown);
            }
        }
        return NativeStep::Done(finish(heap));
    }
    let method = match &iterable {
        Value::Object(id) => super::generic::proxy_iterate(&iterable, heap).unwrap_or_else(|| heap.get_prop(*id, "Symbol.iterator")),
        Value::Generator(_) => {
            return iterate_steps(iterable, heap, each, finish, abrupt);
        }
        Value::Array(_) => crate::vm::props::resolve_get_prop(&iterable, "Symbol.iterator", None, heap),
        _ => Value::Undefined,
    };
    if !super::is_callable_value(&method, heap) {
        let error = super::error::type_error(&[Value::String(JsStr::from("object is not iterable".to_string()))], heap);
        return abrupt(heap, error);
    }
    let catch = abrupt.clone();
    NativeStep::Try {
        callee: method,
        this_arg: iterable,
        args: Vec::new(),
        then: Box::new(move |iterator, heap| iterate_steps(iterator, heap, each, finish, abrupt)),
        catch: Box::new(move |thrown, heap| catch(heap, thrown)),
    }
}

/// `Get(target, key)` for one step of an iteration: a script getter runs as
/// a call whose throw goes to `abrupt`.
pub fn get_step(target: Value, key: &str, heap: &mut Heap, then: NativeThen, abrupt: AbruptFn) -> NativeStep {
    let holder = match &target {
        Value::Object(id) => Some(*id),
        Value::Function(index) => heap.function_object(false, *index),
        Value::DynamicFunction(index) => heap.function_object(true, *index),
        _ => None,
    };
    if let Some(id) = holder
        && let (getter, _) = heap.js_accessor(id, key).unwrap_or((Value::Undefined, Value::Undefined))
        && super::is_callable_value(&getter, heap)
    {
        return NativeStep::Try {
            callee: getter,
            this_arg: target,
            args: Vec::new(),
            then,
            catch: Box::new(move |thrown, heap| abrupt(heap, thrown)),
        };
    }
    let value = crate::vm::props::resolve_get_prop(&target, key, None, heap);
    then(value, heap)
}

fn iterate_steps(
    iterator: Value,
    heap: &mut Heap,
    each: EachFn,
    finish: FinishFn,
    abrupt: AbruptFn,
) -> NativeStep {
    let next = crate::vm::props::resolve_get_prop(&iterator, "next", None, heap);
    if !super::is_callable_value(&next, heap) {
        let error = super::error::type_error(&[Value::String(JsStr::from("iterator.next is not a function".to_string()))], heap);
        return abrupt(heap, error);
    }
    let catch = abrupt.clone();
    NativeStep::Try {
        callee: next,
        this_arg: iterator.clone(),
        args: Vec::new(),
        then: Box::new(move |result, heap| {
            let Value::Object(result_id) = result else {
                let error = super::error::type_error(&[Value::String(JsStr::from("iterator result is not an object".to_string()))], heap);
                return abrupt(heap, error);
            };
            let result = Value::Object(result_id);
            let done_abrupt = abrupt.clone();
            get_step(
                result.clone(),
                "done",
                heap,
                Box::new(move |done, heap| {
                    if super::is_truthy(&done) {
                        return NativeStep::Done(finish(heap));
                    }
                    let value_abrupt = abrupt.clone();
                    get_step(
                        result,
                        "value",
                        heap,
                        Box::new(move |value, heap| {
                            if let Err(thrown) = each(heap, value) {
                                return close_iterator_with(iterator, thrown, heap, abrupt);
                            }
                            iterate_steps(iterator, heap, each, finish, abrupt)
                        }),
                        value_abrupt,
                    )
                }),
                done_abrupt,
            )
        }),
        catch: Box::new(move |thrown, heap| catch(heap, thrown)),
    }
}

/// `IteratorClose` after an abrupt completion: call `iterator.return()` if
/// it has one, then throw the original error whatever `return` did.
pub(super) fn close_iterator(iterator: Value, thrown: Value, heap: &mut Heap) -> NativeStep {
    close_iterator_with(iterator, thrown, heap, Rc::new(|_, thrown| NativeStep::Throw(thrown)))
}

/// `close_iterator` that hands the original error to `abrupt`.
fn close_iterator_with(iterator: Value, thrown: Value, heap: &mut Heap, abrupt: AbruptFn) -> NativeStep {
    let close = crate::vm::props::resolve_get_prop(&iterator, "return", None, heap);
    if !super::is_callable_value(&close, heap) {
        return abrupt(heap, thrown);
    }
    let again = thrown.clone();
    let on_catch = abrupt.clone();
    NativeStep::Try {
        callee: close,
        this_arg: iterator,
        args: Vec::new(),
        then: Box::new(move |_, heap| abrupt(heap, thrown)),
        catch: Box::new(move |_, heap| on_catch(heap, again)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first(args: &[Value], _: &mut Heap) -> Value {
        args.get(1).cloned().unwrap_or(Value::Undefined)
    }

    #[test]
    fn positions_without_objects_call_the_builtin_directly() {
        let mut heap = Heap::new();
        let result = with_numbers_at(&[Value::Undefined, Value::Int(3)], &[1], false, first, &mut heap);
        assert!(matches!(result, Ok(Value::Int(3))));
    }

    #[test]
    fn a_symbol_at_a_position_throws() {
        let mut heap = Heap::new();
        let symbol = Value::Symbol(heap.alloc_symbol(None));
        let result = with_numbers_at(&[Value::Undefined, symbol], &[1], false, first, &mut heap);
        assert!(matches!(result, Err(BuiltinError::Throw(_))));
    }
}
