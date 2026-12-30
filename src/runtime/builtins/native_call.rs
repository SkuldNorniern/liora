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
    /// The realm of the builtin that waits.
    pub realm: u32,
}

pub enum Catch {
    Once(NativeThen),
    Fixed(Resume),
    /// The continuation in `then` takes it.
    Turns,
}

impl Link {
    /// The same, for a builtin of realm `realm`.
    pub fn of(mut self, realm: u32) -> Self {
        self.realm = realm;
        self
    }

    pub fn once(then: NativeThen, catch: Option<NativeThen>) -> Self {
        Self { then: Then::Once(then), catch: catch.map(Catch::Once), state: Vec::new(), realm: 0 }
    }

    pub fn turns(then: Box<dyn Turns>) -> Self {
        let catch = then.catches().then_some(Catch::Turns);
        Self { then: Then::Turns(then), catch, state: Vec::new(), realm: 0 }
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
            Some(Catch::Turns) => match self.then {
                Then::Turns(turns) => turns.caught(thrown, heap),
                _ => NativeStep::Throw(thrown),
            },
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

    /// Whether a throw from the call it waits on comes to `caught` instead of passing it.
    fn catches(&self) -> bool {
        false
    }

    fn caught(self: Box<Self>, thrown: Value, _heap: &mut Heap) -> NativeStep {
        NativeStep::Throw(thrown)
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
            heap.park_native_then(Link { then: Then::Fixed(then), catch: catch.map(Catch::Fixed), state, realm: 0 });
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
    if super::proxy::is_proxy_object(value, heap) {
        return true;
    }
    let default_to_string = super::resolve("Object", "toString");
    let default_value_of = super::resolve("Object", "valueOf");
    let is_default = |found: Value, default: Option<u32>| match found {
        Value::Undefined => false,
        Value::Builtin(id) => Some(id) == default,
        _ => false,
    };
    !matches!(heap.get_prop(*id, "Symbol.toPrimitive"), Value::Undefined)
        || !is_default(heap.get_prop(*id, "toString"), default_to_string)
        || !is_default(heap.get_prop(*id, "valueOf"), default_value_of)
        // The default `toString` reads the tag.
        || heap.object_has_property(*id, "Symbol.toStringTag")
        || ["Symbol.toPrimitive", "toString", "valueOf"].iter().any(|key| heap.js_accessor(*id, key).is_some())
        || super::internal::is_arguments_object(heap, *id)
}

/// `ToPrimitive(value, hint)`: `Symbol.toPrimitive`, else `valueOf` and
/// `toString` in the hint's order. Primitives pass straight through.
pub fn to_primitive(value: Value, hint: Hint, heap: &mut Heap, then: ThenValue) -> NativeStep {
    to_primitive_after(value, hint, heap, After::Closure(then))
}

/// `to_primitive` whose continuation holds only `state`, which the collector sees while script runs.
pub fn to_primitive_with(value: Value, hint: Hint, heap: &mut Heap, state: Vec<Value>, then: Resume) -> NativeStep {
    to_primitive_after(value, hint, heap, After::Fixed(state, then))
}

/// `to_primitive` that goes on as the continuation `then`, which says what it holds.
pub fn to_primitive_then(value: Value, hint: Hint, heap: &mut Heap, then: Box<dyn Turns>) -> NativeStep {
    to_primitive_after(value, hint, heap, After::Turns(then))
}

/// What a conversion does with the primitive.
enum After {
    Closure(ThenValue),
    Fixed(Vec<Value>, Resume),
    Turns(Box<dyn Turns>),
}

impl After {
    fn run(self, primitive: Value, heap: &mut Heap) -> NativeStep {
        match self {
            Self::Closure(then) => then(primitive, heap),
            Self::Fixed(state, then) => then(state, primitive, heap),
            Self::Turns(then) => then.turn(primitive, heap),
        }
    }
}

/// What a conversion waits for: the result of the call it asked for, or a getter that reads the
/// method to call.
#[derive(Clone, Copy)]
enum Reading {
    Call,
    Exotic(Hint),
    Method,
}

/// A conversion waiting on `Symbol.toPrimitive` (`order` is `None`) or on one of the methods of
/// `order`, the first of which has been called.
struct Conversion {
    value: Value,
    order: Option<&'static [&'static str]>,
    after: After,
    reading: Reading,
}

impl Turns for Conversion {
    fn turn(self: Box<Self>, result: Value, heap: &mut Heap) -> NativeStep {
        let Self { value, order, after, reading } = *self;
        match (reading, order) {
            (Reading::Exotic(hint), _) => exotic_found(value, hint, result, heap, after),
            (Reading::Method, Some(order)) => method_found(value, order, result, heap, after),
            (_, None) if is_object(&result) => NativeStep::Throw(super::error::type_error(&[Value::String(JsStr::from("Cannot convert object to primitive value".to_string()))], heap)),
            (_, Some(rest)) if is_object(&result) => ordinary_after(value, &rest[1..], heap, after),
            _ => after.run(result, heap),
        }
    }

    fn held(&self, out: &mut Vec<Value>) -> bool {
        out.push(self.value.clone());
        match &self.after {
            After::Fixed(state, _) => {
                out.extend(state.iter().cloned());
                true
            }
            After::Turns(turns) => turns.held(out),
            After::Closure(_) => false,
        }
    }
}

fn to_primitive_after(value: Value, hint: Hint, heap: &mut Heap, then: After) -> NativeStep {
    // A plain array of primitives converts through `Array.prototype.toString`, which joins it.
    if let Value::Array(id) = value
        && super::array::joins_natively(heap, id)
        && matches!(heap.get_array_prop(id, "toString"), Value::Builtin(found) if Some(found) == super::resolve("Array", "toString"))
        && heap.get_array_prop(id, "Symbol.toPrimitive") == Value::Undefined
    {
        let joined = super::array::join(&[value], heap);
        return then.run(joined, heap);
    }
    if !is_object(&value) {
        return then.run(value, heap);
    }
    if let Some((callee, args)) = proxy_get(&value, "Symbol.toPrimitive", heap) {
        return NativeStep::Repeat { callee, this_arg: Value::Undefined, args, then: Box::new(Conversion { value, order: None, after: then, reading: Reading::Exotic(hint) }) };
    }
    if let Some(getter) = getter_of(&value, "Symbol.toPrimitive", heap) {
        let this_arg = value.clone();
        return NativeStep::Repeat { callee: getter, this_arg, args: Vec::new(), then: Box::new(Conversion { value, order: None, after: then, reading: Reading::Exotic(hint) }) };
    }
    let exotic = property(&value, "Symbol.toPrimitive", heap);
    exotic_found(value, hint, exotic, heap, then)
}

fn exotic_found(value: Value, hint: Hint, exotic: Value, heap: &mut Heap, then: After) -> NativeStep {
    if matches!(exotic, Value::Undefined | Value::Null)
        && let Value::Object(id) = value
        && let Some(symbol @ Value::Symbol(_)) = heap.wrapped_primitive(id)
    {
        return then.run(symbol, heap);
    }
    if !matches!(exotic, Value::Undefined | Value::Null) {
        if !super::is_callable_value(&exotic, heap) {
            return NativeStep::Throw(super::error::type_error(&[Value::String(JsStr::from("Symbol.toPrimitive is not a function".to_string()))], heap));
        }
        let name = match hint {
            Hint::Default => "default",
            Hint::Number => "number",
            Hint::String => "string",
        };
        return NativeStep::Repeat {
            callee: exotic,
            this_arg: value.clone(),
            args: vec![Value::String(JsStr::from(name.to_string()))],
            then: Box::new(Conversion { value, order: None, after: then, reading: Reading::Call }),
        };
    }
    // A date prefers its text unless a number is asked for.
    let text_first = hint == Hint::String || (hint == Hint::Default && matches!(value, Value::Date(_)));
    let order: &'static [&'static str] = if text_first { &["toString", "valueOf"] } else { &["valueOf", "toString"] };
    ordinary_after(value, order, heap, then)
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
    let step = ordinary_after(receiver, order, ctx.heap, After::Fixed(Vec::new(), |_, value, _| NativeStep::Done(value)));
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

/// Calls a throwing builtin once its arguments are primitives; it must not need the program.
pub fn finish_with(builtin: fn(&[Value], &mut super::BuiltinContext) -> Result<Value, BuiltinError>, args: &[Value], heap: &mut Heap) -> NativeStep {
    match builtin(args, &mut super::BuiltinContext { heap, program: None }) {
        Ok(value) => NativeStep::Done(value),
        Err(BuiltinError::Throw(thrown)) => NativeStep::Throw(thrown),
        Err(_) => NativeStep::Throw(super::error::type_error(&[Value::String(JsStr::from("unsupported call".to_string()))], heap)),
    }
}

/// Runs `builtin` with the argument at `position` converted to a primitive first, which may run script.
pub fn with_primitive_at(args: &[Value], position: usize, hint: Hint, builtin: fn(&[Value], &mut super::BuiltinContext) -> Result<Value, BuiltinError>, ctx: &mut super::BuiltinContext) -> Result<Value, BuiltinError> {
    match args.get(position) {
        Some(value) if needs_to_primitive(value, ctx.heap) => {
            let mut args = args.to_vec();
            let value = args[position].clone();
            let step = to_primitive(value, hint, ctx.heap, Box::new(move |primitive, heap| {
                args[position] = primitive;
                finish_with(builtin, &args, heap)
            }));
            run(step, ctx.heap)
        }
        _ => builtin(args, ctx),
    }
}

/// Runs `builtin` with the arguments at `positions` converted as property keys: an object
/// becomes its primitive (string hint), which may run script.
pub fn with_keys_at(args: &[Value], positions: &'static [usize], builtin: fn(&[Value], &mut Heap) -> Value, heap: &mut Heap) -> Result<Value, BuiltinError> {
    if !positions.iter().any(|&position| args.get(position).is_some_and(|value| !value.is_primitive())) {
        return Ok(builtin(args, heap));
    }
    run(keys_from(args.to_vec(), positions, 0, builtin, heap), heap)
}

fn keys_from(args: Vec<Value>, positions: &'static [usize], from: usize, builtin: fn(&[Value], &mut Heap) -> Value, heap: &mut Heap) -> NativeStep {
    let Some(slot) = (from..positions.len()).find(|&slot| args.get(positions[slot]).is_some_and(|value| needs_to_primitive(value, heap))) else {
        return NativeStep::Done(builtin(&args, heap));
    };
    let index = positions[slot];
    let value = args[index].clone();
    to_primitive_then(value, Hint::String, heap, Box::new(Converting { args, index, kind: Argument::Keys { positions, slot }, builtin }))
}

/// Arguments being converted for a builtin, one after the other.
struct Converting {
    args: Vec<Value>,
    index: usize,
    kind: Argument,
    builtin: fn(&[Value], &mut Heap) -> Value,
}

enum Argument {
    Each(Hint),
    Numbers { positions: &'static [usize], slot: usize },
    Keys { positions: &'static [usize], slot: usize },
}

impl Turns for Converting {
    fn turn(mut self: Box<Self>, primitive: Value, heap: &mut Heap) -> NativeStep {
        match self.kind {
            Argument::Each(hint) => {
                self.args[self.index] = primitive;
                convert_from(self.args, self.index + 1, hint, self.builtin, heap)
            }
            Argument::Numbers { positions, slot } => {
                if matches!(primitive, Value::Symbol(_) | Value::BigInt(_)) {
                    return NativeStep::Throw(super::error::type_error(&[Value::String(JsStr::from("Cannot convert a Symbol or BigInt value to a number".to_string()))], heap));
                }
                self.args[self.index] = primitive;
                numbers_from(self.args, positions, slot + 1, self.builtin, heap)
            }
            Argument::Keys { positions, slot } => {
                self.args[self.index] = primitive;
                keys_from(self.args, positions, slot + 1, self.builtin, heap)
            }
        }
    }

    fn held(&self, out: &mut Vec<Value>) -> bool {
        out.extend(self.args.iter().cloned());
        true
    }
}

fn numbers_from(args: Vec<Value>, positions: &'static [usize], from: usize, builtin: fn(&[Value], &mut Heap) -> Value, heap: &mut Heap) -> NativeStep {
    let Some(slot) = (from..positions.len()).find(|&slot| positions[slot] < args.len() && (is_object(&args[positions[slot]]) || matches!(args[positions[slot]], Value::Symbol(_) | Value::BigInt(_)))) else {
        return NativeStep::Done(builtin(&args, heap));
    };
    let index = positions[slot];
    let value = args[index].clone();
    let converting = Box::new(Converting { args, index, kind: Argument::Numbers { positions, slot }, builtin });
    if is_object(&value) {
        to_primitive_then(value, Hint::Number, heap, converting)
    } else {
        converting.turn(value, heap)
    }
}

fn convert_from(args: Vec<Value>, from: usize, hint: Hint, builtin: fn(&[Value], &mut Heap) -> Value, heap: &mut Heap) -> NativeStep {
    let Some(index) = (from..args.len()).find(|&i| needs_to_primitive(&args[i], heap)) else {
        return NativeStep::Done(builtin(&args, heap));
    };
    let value = args[index].clone();
    to_primitive_then(value, hint, heap, Box::new(Converting { args, index, kind: Argument::Each(hint), builtin }))
}

fn property(value: &Value, key: &str, heap: &mut Heap) -> Value {
    match value {
        Value::Object(id) => heap.get_prop(*id, key),
        other => crate::vm::props::resolve_get_prop(other, key, None, heap),
    }
}

pub(crate) fn is_object(value: &Value) -> bool {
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

fn ordinary_after(value: Value, order: &'static [&'static str], heap: &mut Heap, then: After) -> NativeStep {
    let Some((name, _)) = order.split_first() else {
        return NativeStep::Throw(super::error::type_error(&[Value::String(JsStr::from("Cannot convert object to primitive value".to_string()))], heap));
    };
    if let Some((callee, args)) = proxy_get(&value, name, heap) {
        return NativeStep::Repeat { callee, this_arg: Value::Undefined, args, then: Box::new(Conversion { value, order: Some(order), after: then, reading: Reading::Method }) };
    }
    if let Some(getter) = getter_of(&value, name, heap) {
        let this_arg = value.clone();
        return NativeStep::Repeat { callee: getter, this_arg, args: Vec::new(), then: Box::new(Conversion { value, order: Some(order), after: then, reading: Reading::Method }) };
    }
    let method = property(&value, name, heap);
    method_found(value, order, method, heap, then)
}

fn method_found(value: Value, order: &'static [&'static str], method: Value, heap: &mut Heap, then: After) -> NativeStep {
    if !super::is_callable_value(&method, heap) {
        return ordinary_after(value, &order[1..], heap, then);
    }
    NativeStep::Repeat {
        callee: method,
        this_arg: value.clone(),
        args: Vec::new(),
        then: Box::new(Conversion { value, order: Some(order), after: then, reading: Reading::Call }),
    }
}

/// `ToPropertyKey`: `ToPrimitive` with the string hint, then the key text.
pub fn to_property_key(value: Value, heap: &mut Heap, then: Box<dyn FnOnce(String, &mut Heap) -> NativeStep>) -> NativeStep {
    to_primitive(value, Hint::String, heap, Box::new(move |primitive, heap| {
        let key = super::to_prop_key_with_heap(&primitive, heap);
        then(key, heap)
    }))
}

/// What a walk over an iterable does with each value, and at its end. Everything it keeps is in
/// `state`, which the collector sees while script runs.
pub struct Items {
    pub state: Vec<Value>,
    /// Sees every value and may throw.
    pub each: fn(&mut Heap, &mut Vec<Value>, Value) -> Result<(), Value>,
    /// Makes the result once the iterable is done.
    pub finish: fn(&mut Heap, Vec<Value>) -> Value,
    /// Takes an error from the iteration itself (`[Symbol.iterator]`, `next`, `done`, `value`,
    /// `each`), such as a combinator rejecting its result.
    pub abrupt: fn(&mut Heap, Vec<Value>, Value) -> NativeStep,
}

impl Items {
    /// A walk whose iteration errors are thrown by the builtin.
    pub fn new(state: Vec<Value>, each: fn(&mut Heap, &mut Vec<Value>, Value) -> Result<(), Value>, finish: fn(&mut Heap, Vec<Value>) -> Value) -> Self {
        Self { state, each, finish, abrupt: |_, _, thrown| NativeStep::Throw(thrown) }
    }
}

/// The values of an array, string, Map, Set or typed array, read without script.
pub fn direct_values(iterable: &Value, heap: &mut Heap) -> Option<Vec<Value>> {
    match iterable {
        Value::Array(id)
            if (heap.array_attrs_is_empty() || !heap.array_has_accessors(*id))
                && (!heap.array_has_holes(*id) || super::generic::array_world_pristine(heap))
                && heap.array_iterates_with_builtin(*id, super::resolve("Array", "values").unwrap_or(u32::MAX)) =>
        {
            Some(heap.array_elements(*id).map(<[Value]>::to_vec).unwrap_or_default())
        }
        Value::String(text) => Some(text.code_point_texts().map(Value::String).collect()),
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
        Value::Object(id) => {
            let view = heap.typed_view(*id)?;
            Some((0..heap.typed_length_checked(view)?).map(|i| heap.typed_get(view, i)).collect())
        }
        _ => None,
    }
}

/// Walks any iterable (`for...of` semantics): arrays, strings, Maps, Sets
/// and typed arrays directly; other objects through `[Symbol.iterator]()`
/// and `next()`, which may be script.
pub fn for_each_value(iterable: Value, heap: &mut Heap, mut items: Items) -> NativeStep {
    let direct = direct_values(&iterable, heap);
    if let Some(values) = direct {
        for value in values {
            if let Err(thrown) = (items.each)(heap, &mut items.state, value) {
                return (items.abrupt)(heap, items.state, thrown);
            }
        }
        return NativeStep::Done((items.finish)(heap, items.state));
    }
    if matches!(iterable, Value::Object(_))
        && let Some(getter) = getter_of(&iterable, "Symbol.iterator", heap)
    {
        let items = Iteration { stage: Stage::Accessor, iterator: iterable.clone(), next: Value::Undefined, result: Value::Undefined, items };
        return NativeStep::Repeat { callee: getter, this_arg: iterable, args: Vec::new(), then: Box::new(items) };
    }
    let method = match &iterable {
        Value::Object(id) => super::generic::proxy_iterate(&iterable, heap).unwrap_or_else(|| heap.get_prop(*id, "Symbol.iterator")),
        Value::Generator(_) => {
            return Iteration::start(iterable, heap, items);
        }
        Value::Array(_) | Value::Bool(_) | Value::Int(_) | Value::Number(_) | Value::BigInt(_) | Value::Symbol(_) => crate::vm::props::resolve_get_prop(&iterable, "Symbol.iterator", None, heap),
        _ => Value::Undefined,
    };
    if !super::is_callable_value(&method, heap) {
        let error = super::error::type_error(&[Value::String(JsStr::from("object is not iterable".to_string()))], heap);
        return (items.abrupt)(heap, items.state, error);
    }
    NativeStep::Repeat {
        callee: method,
        this_arg: iterable,
        args: Vec::new(),
        then: Box::new(Iteration { stage: Stage::Method, iterator: Value::Undefined, next: Value::Undefined, result: Value::Undefined, items }),
    }
}


enum Stage {
    /// Waiting for the getter of `Symbol.iterator`.
    Accessor,
    /// Waiting for `[Symbol.iterator]()`.
    Method,
    /// Waiting for the getter of `next`.
    NextGetter,
    /// Waiting for `next()`.
    Next,
    /// Waiting for the getter of `done`.
    Done,
    /// Waiting for the getter of `value`.
    Value,
    /// Waiting for `return()`, after `each` threw this.
    Closing(Value),
}

/// A walk over an iterable that goes through script, as a continuation.
struct Iteration {
    stage: Stage,
    iterator: Value,
    /// `next` of the iterator, read once.
    next: Value,
    /// The result object of `next()` that is being read.
    result: Value,
    items: Items,
}

impl Iteration {
    fn start(iterator: Value, heap: &mut Heap, items: Items) -> NativeStep {
        Box::new(Self { stage: Stage::Method, iterator: Value::Undefined, next: Value::Undefined, result: Value::Undefined, items }).begin(iterator, heap)
    }

    fn fail(self: Box<Self>, thrown: Value, heap: &mut Heap) -> NativeStep {
        (self.items.abrupt)(heap, self.items.state, thrown)
    }

    fn begin(mut self: Box<Self>, iterator: Value, heap: &mut Heap) -> NativeStep {
        self.iterator = iterator;
        if let Some(getter) = getter_of(&self.iterator, "next", heap) {
            self.stage = Stage::NextGetter;
            let this_arg = self.iterator.clone();
            return NativeStep::Repeat { callee: getter, this_arg, args: Vec::new(), then: self };
        }
        self.next = crate::vm::props::resolve_get_prop(&self.iterator, "next", None, heap);
        self.again(heap)
    }

    fn again(mut self: Box<Self>, heap: &mut Heap) -> NativeStep {
        let next = self.next.clone();
        if !super::is_callable_value(&next, heap) {
            let error = super::error::type_error(&[Value::String(JsStr::from("iterator.next is not a function".to_string()))], heap);
            return self.fail(error, heap);
        }
        self.stage = Stage::Next;
        NativeStep::Repeat { callee: next, this_arg: self.iterator.clone(), args: Vec::new(), then: self }
    }

    /// Reads `key` of the result: a script getter is a call, anything else is read now.
    fn read(self: Box<Self>, key: &str, stage: Stage, heap: &mut Heap) -> NativeStep {
        let result = self.result.clone();
        if let Some(getter) = getter_of(&result, key, heap) {
            let mut this = self;
            this.stage = stage;
            return NativeStep::Repeat { callee: getter, this_arg: result, args: Vec::new(), then: this };
        }
        let value = crate::vm::props::resolve_get_prop(&result, key, None, heap);
        self.arrived(stage, value, heap)
    }

    fn arrived(mut self: Box<Self>, stage: Stage, value: Value, heap: &mut Heap) -> NativeStep {
        match stage {
            Stage::Done => {
                if super::is_truthy(&value) {
                    return NativeStep::Done((self.items.finish)(heap, self.items.state));
                }
                self.read("value", Stage::Value, heap)
            }
            Stage::Value => {
                self.result = Value::Undefined;
                if let Err(thrown) = (self.items.each)(heap, &mut self.items.state, value) {
                    return self.close(thrown, heap);
                }
                self.again(heap)
            }
            _ => unreachable!("only a read stage arrives with a property"),
        }
    }

    /// `IteratorClose` after an abrupt completion: call `iterator.return()` if it has one, then
    /// hand the original error on whatever `return` did.
    fn close(mut self: Box<Self>, thrown: Value, heap: &mut Heap) -> NativeStep {
        let close = crate::vm::props::resolve_get_prop(&self.iterator, "return", None, heap);
        if !super::is_callable_value(&close, heap) {
            return self.fail(thrown, heap);
        }
        let this_arg = self.iterator.clone();
        self.stage = Stage::Closing(thrown);
        NativeStep::Repeat { callee: close, this_arg, args: Vec::new(), then: self }
    }
}

impl Turns for Iteration {
    fn turn(mut self: Box<Self>, result: Value, heap: &mut Heap) -> NativeStep {
        match std::mem::replace(&mut self.stage, Stage::Next) {
            Stage::Method => self.begin(result, heap),
            Stage::NextGetter => {
                self.next = result;
                self.again(heap)
            }
            Stage::Accessor => {
                if !super::is_callable_value(&result, heap) {
                    let error = super::error::type_error(&[Value::String(JsStr::from("object is not iterable".to_string()))], heap);
                    return self.fail(error, heap);
                }
                self.stage = Stage::Method;
                let this_arg = self.iterator.clone();
                NativeStep::Repeat { callee: result, this_arg, args: Vec::new(), then: self }
            }
            Stage::Next => {
                if !matches!(result, Value::Object(_)) {
                    let error = super::error::type_error(&[Value::String(JsStr::from("iterator result is not an object".to_string()))], heap);
                    return self.fail(error, heap);
                }
                self.result = result;
                self.read("done", Stage::Done, heap)
            }
            stage @ (Stage::Done | Stage::Value) => self.arrived(stage, result, heap),
            Stage::Closing(thrown) => self.fail(thrown, heap),
        }
    }

    fn catches(&self) -> bool {
        true
    }

    fn caught(mut self: Box<Self>, thrown: Value, heap: &mut Heap) -> NativeStep {
        match std::mem::replace(&mut self.stage, Stage::Next) {
            Stage::Closing(original) => self.fail(original, heap),
            _ => self.fail(thrown, heap),
        }
    }

    fn held(&self, out: &mut Vec<Value>) -> bool {
        out.extend([self.iterator.clone(), self.next.clone(), self.result.clone()]);
        out.extend(self.items.state.iter().cloned());
        if let Stage::Closing(thrown) = &self.stage {
            out.push(thrown.clone());
        }
        true
    }
}

/// `IteratorClose` after an abrupt completion: call `iterator.return()` if
/// it has one, then throw the original error whatever `return` did.
pub(super) fn close_iterator(iterator: Value, thrown: Value, heap: &mut Heap) -> NativeStep {
    let close = crate::vm::props::resolve_get_prop(&iterator, "return", None, heap);
    if !super::is_callable_value(&close, heap) {
        return NativeStep::Throw(thrown);
    }
    NativeStep::try_with(close, iterator, Vec::new(), vec![thrown], rethrow, rethrow)
}

fn rethrow(state: Vec<Value>, _: Value, _: &mut Heap) -> NativeStep {
    NativeStep::Throw(state.into_iter().next().unwrap_or(Value::Undefined))
}

pub type AbruptFn = Rc<dyn Fn(&mut Heap, Value) -> NativeStep>;

/// The script getter `key` of `target` that a `Get` has to call, if there is one.
pub fn getter_of(target: &Value, key: &str, heap: &mut Heap) -> Option<Value> {
    let holder = match target {
        Value::Object(id) => Some(*id),
        Value::Function(index) => heap.function_object(false, *index),
        Value::DynamicFunction(index) => heap.function_object(true, *index),
        Value::Array(_) => heap.property_holder(target).or_else(|| heap.exotic_prototype(target)).or(heap.array_prototype_id()),
        Value::Map(_) | Value::Set(_) | Value::Date(_) | Value::Promise(_) | Value::Generator(_) => heap.property_holder(target),
        Value::String(_) | Value::Int(_) | Value::Number(_) | Value::Bool(_) | Value::Symbol(_) | Value::BigInt(_) => heap.primitive_prototype(target),
        _ => None,
    }?;
    let (getter, _) = heap.js_accessor(holder, key).unwrap_or((Value::Undefined, Value::Undefined));
    super::is_callable_value(&getter, heap).then_some(getter)
}

/// The `Reflect.get` call that reads `key` of a proxy through its `get` trap.
pub fn proxy_get(target: &Value, key: &str, heap: &Heap) -> Option<(Value, Vec<Value>)> {
    if !super::proxy::is_proxy_object(target, heap) {
        return None;
    }
    let reflect_get = super::resolve("Reflect", "get")?;
    Some((Value::Builtin(reflect_get), vec![target.clone(), heap.property_key_value(key)]))
}

/// `get_step` whose continuations hold only `state`: `then` gets the value, `abrupt` what a
/// getter threw.
pub fn get_with(target: Value, key: &str, heap: &mut Heap, state: Vec<Value>, then: Resume, abrupt: Resume) -> NativeStep {
    if let Some((callee, args)) = proxy_get(&target, key, heap) {
        return NativeStep::try_with(callee, Value::Undefined, args, state, then, abrupt);
    }
    if let Some(getter) = getter_of(&target, key, heap) {
        return NativeStep::try_with(getter, target, Vec::new(), state, then, abrupt);
    }
    let value = crate::vm::props::resolve_get_prop(&target, key, None, heap);
    then(state, value, heap)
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

    use crate::realm::probe::{run, stressed};

    const CHURN: &str = "const churn = () => { let k; for (let i = 0; i < 40; i++) k = [i, { i }]; return k; };";
    const GARBAGE: &str = "let k; for (let i = 0; i < 300000; i++) { k = [i]; k.push({ i }); s += k.length; }";

    fn same(body: &str, expected: &str) {
        assert_eq!(run(&format!("{CHURN} {body}")).0, expected);
    }

    #[test]
    fn values_a_continuation_holds_survive_collections() {
        same("const v = (n) => ((b) => ({ valueOf() { churn(); return b.n; } }))({ n }); return [v(1) + v(2), v(3) < v(4), v(5) * v(6)];", "3,true,30");
        same("const it = { [Symbol.iterator]() { let i = 0; return { next() { churn(); return i < 4 ? { done: false, value: { v: i++ } } : { done: true }; } }; } }; const all = [...it]; return [all.map(o => o.v), new Set(all).size];", "0,1,2,3,4");
        same("const l = { size: 2, has() { churn(); return true; }, keys() { churn(); return [{ k: 1 }, { k: 2 }].values(); } }; return [...new Set([{ k: 0 }]).union(l)].map(o => o.k);", "0,1,2");
        same("return [{ t: 1 }, eval('churn(); 2'), { t: 3 }].map(x => x.t ?? x);", "1,2,3");
        same("return [1, 2, 3].values().map(x => { churn(); return { x }; }).filter(o => o.x > 1).toArray().map(o => o.x);", "2,3");
        same("return Object.entries({ get a() { churn(); return { n: 1 }; }, b: 2 }).map(([k, v]) => k + JSON.stringify(v));", "a{\"n\":1},b2");
    }

    #[test]
    fn callbacks_run_by_continuations_free_their_garbage() {
        if stressed() {
            return;
        }
        for body in [
            format!("const o = {{ valueOf() {{ {GARBAGE} return 1; }} }}; return +o + s;"),
            format!("const it = {{ [Symbol.iterator]() {{ return {{ next() {{ {GARBAGE} return {{ done: true }}; }} }}; }} }}; [...it]; return s;"),
            format!("return eval('{GARBAGE}') ?? s;"),
            format!("new Set([1]).union({{ size: 1, has() {{ return true; }}, keys() {{ {GARBAGE} return [2].values(); }} }}); return s;"),
        ] {
            let made = run(&format!("let s = 0; {body}")).1;
            assert!(made < 200_000, "{made} left by {body}");
        }
    }
}
