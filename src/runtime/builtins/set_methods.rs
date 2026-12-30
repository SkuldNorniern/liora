//! The set-algebra methods of `Set.prototype` (`union`, `intersection`,
//! `difference`, `symmetricDifference`, `isSubsetOf`, `isSupersetOf`,
//! `isDisjointFrom`). The other argument is read as a set-like record: its
//! `size`, `has` and `keys` are used, and `has` and the keys iterator may be
//! script, so the methods run as continuations of [`NativeStep`].
use crate::runtime::JsStr;

use super::native_call::{self, NativeStep, Turns};
use super::{BuiltinContext, BuiltinError, error, is_callable_value, is_truthy, to_number};
use crate::runtime::{Heap, Value};
use crate::vm::props::resolve_get_prop;

/// GetSetRecord: the `size`, `has` and `keys` of a set-like argument.
#[derive(Clone)]
struct SetRecord {
    object: Value,
    size: f64,
    has: Value,
    keys: Value,
}

fn thrown(heap: &mut Heap, kind: &str, message: &str) -> Value {
    let text = Value::String(JsStr::from(message.to_string()));
    match kind {
        "RangeError" => error::range_error(&[text], heap),
        _ => error::type_error(&[text], heap),
    }
}

fn is_object(value: &Value) -> bool {
    matches!(
        value,
        Value::Object(_)
            | Value::Array(_)
            | Value::Map(_)
            | Value::Set(_)
            | Value::Date(_)
            | Value::Function(_)
            | Value::DynamicFunction(_)
            | Value::Builtin(_)
            | Value::BoundBuiltin(..)
            | Value::BoundFunction(..)
            | Value::Generator(_)
            | Value::Promise(_)
    )
}

const UNION: i32 = 0;
const INTERSECTION: i32 = 1;
const DIFFERENCE: i32 = 2;
const SYMMETRIC_DIFFERENCE: i32 = 3;
const IS_SUBSET_OF: i32 = 4;
const IS_SUPERSET_OF: i32 = 5;
const IS_DISJOINT_FROM: i32 = 6;

/// GetSetRecord, step by step because `size`, `has` and `keys` may be getters and `size` may be
/// an object. The state is `[this, other, size, has, keys, method]`.
fn with_record(method: i32, this: usize, other: Value, heap: &mut Heap) -> NativeStep {
    if !is_object(&other) {
        return throw_step(heap, "Set operation argument must be an object");
    }
    let state = vec![Value::Set(this), other.clone(), Value::Undefined, Value::Undefined, Value::Undefined, Value::Int(method)];
    native_call::get_with(other, "size", heap, state, size_read, rethrow)
}

fn rethrow(_: Vec<Value>, thrown: Value, _: &mut Heap) -> NativeStep {
    NativeStep::Throw(thrown)
}

fn size_read(state: Vec<Value>, raw: Value, heap: &mut Heap) -> NativeStep {
    match (is_object(&raw), super::resolve("Type", "Number")) {
        (true, Some(number)) => NativeStep::try_with(Value::Builtin(number), Value::Undefined, vec![raw], state, size_converted, rethrow),
        _ => size_converted(state, raw, heap),
    }
}

fn size_converted(mut state: Vec<Value>, raw: Value, heap: &mut Heap) -> NativeStep {
    let number = to_number(&raw);
    if number.is_nan() {
        return throw_step(heap, "Set operation size is not a number");
    }
    let size = number.trunc();
    if size < 0.0 {
        return NativeStep::Throw(thrown(heap, "RangeError", "Set operation size must not be negative"));
    }
    state[2] = Value::Number(size);
    let other = state[1].clone();
    native_call::get_with(other, "has", heap, state, |state, has, heap| {
        if !is_callable_value(&has, heap) {
            return throw_step(heap, "Set operation has is not a function");
        }
        let mut state = state;
        state[3] = has;
        let other = state[1].clone();
        native_call::get_with(other, "keys", heap, state, |mut state, keys, heap| {
            if !is_callable_value(&keys, heap) {
                return throw_step(heap, "Set operation keys is not a function");
            }
            state[4] = keys;
            record_ready(state, heap)
        }, rethrow)
    }, rethrow)
}

fn record_ready(state: Vec<Value>, heap: &mut Heap) -> NativeStep {
    let (Value::Set(this), Value::Number(size), Value::Int(method)) = (state[0].clone(), state[2].clone(), state[5].clone()) else {
        return throw_step(heap, "Set operation state lost");
    };
    let record = SetRecord { object: state[1].clone(), size, has: state[3].clone(), keys: state[4].clone() };
    let own = heap.set_size(this) as f64;
    match method {
        UNION => {
            let result = heap.alloc_set();
            SetWalk::new(Mode::Add, this, result, &record, Value::Set(result)).over_keys(record.keys.clone(), heap)
        }
        INTERSECTION => {
            let result = heap.alloc_set();
            if own <= record.size {
                SetWalk::new(Mode::KeepIfIn, this, result, &record, Value::Set(result)).over_snapshot(heap)
            } else {
                SetWalk::new(Mode::KeepIfThis, this, result, &record, Value::Set(result)).over_keys(record.keys.clone(), heap)
            }
        }
        DIFFERENCE => {
            let result = copy_of(this, heap);
            if own <= record.size {
                SetWalk::new(Mode::RemoveIfIn, this, result, &record, Value::Set(result)).over_snapshot(heap)
            } else {
                SetWalk::new(Mode::Remove, this, result, &record, Value::Set(result)).over_keys(record.keys.clone(), heap)
            }
        }
        SYMMETRIC_DIFFERENCE => {
            let result = heap.alloc_set();
            SetWalk::new(Mode::Toggle, this, result, &record, Value::Set(result)).over_keys(record.keys.clone(), heap)
        }
        IS_SUBSET_OF if own > record.size => NativeStep::Done(Value::Bool(false)),
        IS_SUBSET_OF => SetWalk::new(Mode::SubsetHas, this, this, &record, Value::Bool(true)).over_snapshot(heap),
        IS_SUPERSET_OF if own < record.size => NativeStep::Done(Value::Bool(false)),
        IS_SUPERSET_OF => SetWalk::new(Mode::SupersetHas, this, this, &record, Value::Bool(true)).over_keys(record.keys.clone(), heap),
        _ if own <= record.size => SetWalk::new(Mode::DisjointHas, this, this, &record, Value::Bool(true)).over_snapshot(heap),
        _ => SetWalk::new(Mode::DisjointThis, this, this, &record, Value::Bool(true)).over_keys(record.keys.clone(), heap),
    }
}

fn normalize(value: Value) -> Value {
    match value {
        Value::Number(n) if n == 0.0 => Value::Int(0),
        other => other,
    }
}

fn throw_step(heap: &mut Heap, message: &str) -> NativeStep {
    NativeStep::Throw(thrown(heap, "TypeError", message))
}

/// What a method does with each element of the other set: the keys of a set-like record, or a
/// snapshot of this set.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// `union`: add to the result.
    Add,
    /// `intersection` over a snapshot: keep what `other.has` accepts.
    KeepIfIn,
    /// `intersection` over keys: keep what this set has.
    KeepIfThis,
    /// `difference` over a snapshot: drop what `other.has` accepts.
    RemoveIfIn,
    /// `difference` over keys: drop it.
    Remove,
    /// `symmetricDifference`.
    Toggle,
    /// `isSubsetOf`: `other.has` must accept it.
    SubsetHas,
    /// `isSupersetOf`: this set must have it, or the keys iterator is closed.
    SupersetHas,
    /// `isDisjointFrom` over a snapshot: `other.has` must refuse it.
    DisjointHas,
    /// `isDisjointFrom` over keys: this set must not have it, or the keys iterator is closed.
    DisjointThis,
}

enum Stage {
    /// Waiting for `keys()`.
    Keys,
    /// Waiting for the getter of `next`.
    NextMethod,
    /// Waiting for `next()`.
    Next,
    /// Waiting for the `done` of the result.
    DoneRead,
    /// Waiting for the `value` of the result.
    ValueRead,
    /// Waiting for `other.has(value)`.
    Has,
    /// Waiting for `return()`; the answer is `false`.
    Closing,
}

/// One set method on its way, as a continuation: everything it holds is in these fields.
struct SetWalk {
    mode: Mode,
    stage: Stage,
    this: usize,
    /// The set the method builds, when it builds one.
    result: usize,
    object: Value,
    has: Value,
    /// What the method answers once the elements are gone.
    end: Value,
    /// Where the live walk over `source`, this set unless the argument is a built-in set, goes on next.
    position: Option<usize>,
    source: usize,
    iterating: bool,
    iterator: Value,
    next: Value,
    current: Value,
}

impl SetWalk {
    fn new(mode: Mode, this: usize, result: usize, record: &SetRecord, end: Value) -> Box<Self> {
        Box::new(Self {
            mode,
            stage: Stage::Next,
            this,
            result,
            object: record.object.clone(),
            has: record.has.clone(),
            end,
            position: None,
            source: this,
            iterating: false,
            iterator: Value::Undefined,
            next: Value::Undefined,
            current: Value::Undefined,
        })
    }

    fn copy_into_result(&self, heap: &mut Heap) {
        if matches!(self.mode, Mode::Add | Mode::Toggle) {
            for value in heap.set_values(self.this) {
                heap.set_add(self.result, value);
            }
        }
    }

    /// Walks this set's own elements, those added and deleted on the way included.
    fn over_snapshot(mut self: Box<Self>, heap: &mut Heap) -> NativeStep {
        self.position = Some(0);
        self.step(heap)
    }

    /// Calls `keys()` and walks what it yields.
    fn over_keys(mut self: Box<Self>, keys: Value, heap: &mut Heap) -> NativeStep {
        if let Value::Set(other) = self.object
            && is_native(&keys, "Set", "values")
        {
            self.source = other;
            self.position = Some(0);
            self.copy_into_result(heap);
            return self.step(heap);
        }
        self.stage = Stage::Keys;
        NativeStep::Repeat { callee: keys, this_arg: self.object.clone(), args: Vec::new(), then: self }
    }

    /// The next element, from the live walk or by calling `next()`.
    fn step(mut self: Box<Self>, heap: &mut Heap) -> NativeStep {
        loop {
            if self.iterating {
                self.stage = Stage::Next;
                return NativeStep::Repeat { callee: self.next.clone(), this_arg: self.iterator.clone(), args: Vec::new(), then: self };
            }
            let next = self.position.and_then(|from| heap.set_table(self.source).and_then(|table| table.next_from(from)).map(|(at, key, _)| (at, key.clone())));
            let Some((at, value)) = next else { return NativeStep::Done(self.end) };
            self.position = Some(at + 1);
            match self.element(value, heap) {
                Flow::Next(walk) => self = walk,
                Flow::Out(step) => return step,
            }
        }
    }

    /// `Get(current, key)`, which may be a getter or a proxy trap, continuing at `stage`.
    fn read(mut self: Box<Self>, key: &str, stage: Stage, heap: &mut Heap) -> NativeStep {
        let result = self.current.clone();
        self.stage = stage;
        if let Some((callee, args)) = native_call::proxy_get(&result, key, heap) {
            return NativeStep::Repeat { callee, this_arg: Value::Undefined, args, then: self };
        }
        match native_call::getter_of(&result, key, heap) {
            Some(getter) => NativeStep::Repeat { callee: getter, this_arg: result, args: Vec::new(), then: self },
            None => {
                let value = resolve_get_prop(&result, key, None, heap);
                self.turn(value, heap)
            }
        }
    }

    /// IteratorClose for an early exit, which answers `false`.
    fn close(mut self: Box<Self>, heap: &mut Heap) -> NativeStep {
        let ret = resolve_get_prop(&self.iterator, "return", None, heap);
        if !is_callable_value(&ret, heap) {
            return NativeStep::Done(Value::Bool(false));
        }
        self.stage = Stage::Closing;
        NativeStep::Repeat { callee: ret, this_arg: self.iterator.clone(), args: Vec::new(), then: self }
    }

    /// Handles one element; the walk goes on from the result.
    fn element(mut self: Box<Self>, value: Value, heap: &mut Heap) -> Flow {
        match self.mode {
            Mode::Add => heap.set_add(self.result, value),
            Mode::KeepIfThis => {
                if heap.set_has(self.this, &value) && !heap.set_has(self.result, &value) {
                    heap.set_add(self.result, value);
                }
            }
            Mode::Remove => {
                if let Some(table) = heap.set_table_mut(self.result) {
                    table.delete(&value);
                }
            }
            Mode::Toggle => {
                let in_result = heap.set_has(self.result, &value);
                if heap.set_has(self.this, &value) {
                    if in_result && let Some(table) = heap.set_table_mut(self.result) {
                        table.delete(&value);
                    }
                } else if !in_result {
                    heap.set_add(self.result, value);
                }
            }
            Mode::SupersetHas => {
                if !heap.set_has(self.this, &value) {
                    return Flow::Out(self.close(heap));
                }
            }
            Mode::DisjointThis => {
                if heap.set_has(self.this, &value) {
                    return Flow::Out(self.close(heap));
                }
            }
            Mode::KeepIfIn | Mode::RemoveIfIn | Mode::SubsetHas | Mode::DisjointHas => {
                if let Value::Set(other) = self.object
                    && is_native(&self.has, "Set", "has")
                {
                    let in_other = heap.set_has(other, &value);
                    return match self.found_in_other(in_other, value, heap) {
                        Some(step) => Flow::Out(step),
                        None => Flow::Next(self),
                    };
                }
                self.stage = Stage::Has;
                self.current = value.clone();
                return Flow::Out(NativeStep::Repeat { callee: self.has.clone(), this_arg: self.object.clone(), args: vec![value], then: self });
            }
        }
        Flow::Next(self)
    }

    /// What `has` said of `value`: the answer when the method is settled, `None` to go on.
    fn found_in_other(&self, in_other: bool, value: Value, heap: &mut Heap) -> Option<NativeStep> {
        match self.mode {
            Mode::KeepIfIn if in_other && !heap.set_has(self.result, &value) => heap.set_add(self.result, value),
            Mode::RemoveIfIn if in_other => {
                if let Some(table) = heap.set_table_mut(self.result) {
                    table.delete(&value);
                }
            }
            Mode::SubsetHas if !in_other => return Some(NativeStep::Done(Value::Bool(false))),
            Mode::DisjointHas if in_other => return Some(NativeStep::Done(Value::Bool(false))),
            _ => {}
        }
        None
    }
}

/// How a walk goes on after an element.
enum Flow {
    Next(Box<SetWalk>),
    Out(NativeStep),
}

/// Whether `value` is the built-in method `category.name`.
fn is_native(value: &Value, category: &str, name: &str) -> bool {
    matches!(value, Value::Builtin(id) if Some(*id) == super::resolve(category, name))
}

impl Turns for SetWalk {
    fn turn(mut self: Box<Self>, result: Value, heap: &mut Heap) -> NativeStep {
        match self.stage {
            Stage::Keys => {
                if !is_object(&result) {
                    return throw_step(heap, "keys() must return an object");
                }
                self.iterator = result.clone();
                self.stage = Stage::NextMethod;
                if let Some((callee, args)) = native_call::proxy_get(&result, "next", heap) {
                    return NativeStep::Repeat { callee, this_arg: Value::Undefined, args, then: self };
                }
                match native_call::getter_of(&result, "next", heap) {
                    Some(getter) => NativeStep::Repeat { callee: getter, this_arg: result, args: Vec::new(), then: self },
                    None => {
                        let next = resolve_get_prop(&result, "next", None, heap);
                        self.turn(next, heap)
                    }
                }
            }
            Stage::NextMethod => {
                if !is_callable_value(&result, heap) {
                    return throw_step(heap, "iterator.next is not a function");
                }
                self.next = result;
                self.iterating = true;
                self.copy_into_result(heap);
                self.step(heap)
            }
            Stage::Next => {
                if !is_object(&result) {
                    return throw_step(heap, "iterator result is not an object");
                }
                self.current = result;
                self.read("done", Stage::DoneRead, heap)
            }
            Stage::DoneRead => {
                if is_truthy(&result) {
                    return NativeStep::Done(self.end);
                }
                self.read("value", Stage::ValueRead, heap)
            }
            Stage::ValueRead => {
                self.current = Value::Undefined;
                match self.element(normalize(result), heap) {
                    Flow::Next(walk) => walk.step(heap),
                    Flow::Out(step) => step,
                }
            }
            Stage::Has => {
                let in_other = is_truthy(&result);
                let value = std::mem::replace(&mut self.current, Value::Undefined);
                match self.found_in_other(in_other, value, heap) {
                    Some(step) => step,
                    None => self.step(heap),
                }
            }
            Stage::Closing => NativeStep::Done(Value::Bool(false)),
        }
    }

    fn held(&self, out: &mut Vec<Value>) -> bool {
        out.extend([Value::Set(self.this), Value::Set(self.result), self.object.clone(), self.has.clone(), self.end.clone(), self.iterator.clone(), self.next.clone(), self.current.clone()]);
        true
    }

    fn walks(&self, out: &mut Vec<Value>) {
        out.push(Value::Set(self.this));
    }
}

/// IteratorClose for an early exit, then `then`.
pub(super) fn close_then(iterator: Value, then: Box<dyn FnOnce(&mut Heap) -> NativeStep>, heap: &mut Heap) -> NativeStep {
    let read = native_call::proxy_get(&iterator, "return", heap).or_else(|| native_call::getter_of(&iterator, "return", heap).map(|getter| (getter, Vec::new())));
    if let Some((callee, args)) = read {
        let this = if args.is_empty() { iterator.clone() } else { Value::Undefined };
        return NativeStep::call_held(
            callee,
            this,
            args,
            vec![iterator.clone()],
            Box::new(move |ret, heap| {
                if !is_callable_value(&ret, heap) {
                    return then(heap);
                }
                NativeStep::Call { callee: ret, this_arg: iterator, args: Vec::new(), then: Box::new(move |_, heap| then(heap)) }
            }),
        );
    }
    let ret = resolve_get_prop(&iterator, "return", None, heap);
    if !is_callable_value(&ret, heap) {
        return then(heap);
    }
    NativeStep::Call {
        callee: ret,
        this_arg: iterator,
        args: Vec::new(),
        then: Box::new(move |_, heap| then(heap)),
    }
}

fn receiver(args: &[Value], heap: &mut Heap, method: &str) -> Result<usize, BuiltinError> {
    match args.first() {
        Some(Value::Set(id)) => Ok(*id),
        _ => Err(BuiltinError::Throw(thrown(heap, "TypeError", &format!("Set.prototype.{method} called on incompatible receiver")))),
    }
}

fn copy_of(this: usize, heap: &mut Heap) -> usize {
    let result = heap.alloc_set();
    for value in heap.set_values(this) {
        heap.set_add(result, value);
    }
    result
}

fn run_method(method: i32, name: &str, args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let this = receiver(args, ctx.heap, name)?;
    let other = args.get(1).cloned().unwrap_or(Value::Undefined);
    let step = with_record(method, this, other, ctx.heap);
    native_call::run(step, ctx.heap)
}

pub fn union(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    run_method(UNION, "union", args, ctx)
}

pub fn intersection(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    run_method(INTERSECTION, "intersection", args, ctx)
}

pub fn difference(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    run_method(DIFFERENCE, "difference", args, ctx)
}

pub fn symmetric_difference(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    run_method(SYMMETRIC_DIFFERENCE, "symmetricDifference", args, ctx)
}

pub fn is_subset_of(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    run_method(IS_SUBSET_OF, "isSubsetOf", args, ctx)
}

pub fn is_superset_of(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    run_method(IS_SUPERSET_OF, "isSupersetOf", args, ctx)
}

pub fn is_disjoint_from(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    run_method(IS_DISJOINT_FROM, "isDisjointFrom", args, ctx)
}

#[cfg(test)]
mod tests {
    #[test]
    fn union_copies_this_after_reading_next() {
        let result = crate::driver::Driver::run_to_string(
            "function main() { var set = new Set([1, 2, 3]); var like = { size: 0, has() {}, keys() { return { get next() { set.clear(); set.add(4); return function () { return { done: true }; }; } }; } }; return [...set.union(like)].join() + '|' + [...set.symmetricDifference(like)].join(); }",
        )
        .expect("run");
        assert_eq!(result, "4|4");
    }
}
