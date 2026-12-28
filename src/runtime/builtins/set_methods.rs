//! The set-algebra methods of `Set.prototype` (`union`, `intersection`,
//! `difference`, `symmetricDifference`, `isSubsetOf`, `isSupersetOf`,
//! `isDisjointFrom`). The other argument is read as a set-like record: its
//! `size`, `has` and `keys` are used, and `has` and the keys iterator may be
//! script, so the methods run as continuations of [`NativeStep`].
use crate::runtime::JsStr;

use std::collections::VecDeque;

use super::native_call::{NativeStep, Turns};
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

fn get_set_record(other: &Value, heap: &mut Heap) -> Result<SetRecord, Value> {
    if !is_object(other) {
        return Err(thrown(heap, "TypeError", "Set operation argument must be an object"));
    }
    let raw_size = resolve_get_prop(other, "size", None, heap);
    let number = to_number(&raw_size);
    if number.is_nan() {
        return Err(thrown(heap, "TypeError", "Set operation size is not a number"));
    }
    let size = number.trunc();
    if size < 0.0 {
        return Err(thrown(heap, "RangeError", "Set operation size must not be negative"));
    }
    let has = resolve_get_prop(other, "has", None, heap);
    if !is_callable_value(&has, heap) {
        return Err(thrown(heap, "TypeError", "Set operation has is not a function"));
    }
    let keys = resolve_get_prop(other, "keys", None, heap);
    if !is_callable_value(&keys, heap) {
        return Err(thrown(heap, "TypeError", "Set operation keys is not a function"));
    }
    Ok(SetRecord { object: other.clone(), size, has, keys })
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
    /// Waiting for `next()`.
    Next,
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
    queue: VecDeque<Value>,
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
            queue: VecDeque::new(),
            iterating: false,
            iterator: Value::Undefined,
            next: Value::Undefined,
            current: Value::Undefined,
        })
    }

    /// Walks this set's elements as they are now.
    fn over_snapshot(mut self: Box<Self>, heap: &mut Heap) -> NativeStep {
        self.queue = heap.set_values(self.this).into();
        self.step(heap)
    }

    /// Calls `keys()` and walks what it yields.
    fn over_keys(mut self: Box<Self>, keys: Value) -> NativeStep {
        self.stage = Stage::Keys;
        NativeStep::Repeat { callee: keys, this_arg: self.object.clone(), args: Vec::new(), then: self }
    }

    /// The next element, from the snapshot or by calling `next()`.
    fn step(mut self: Box<Self>, heap: &mut Heap) -> NativeStep {
        if self.iterating {
            self.stage = Stage::Next;
            return NativeStep::Repeat { callee: self.next.clone(), this_arg: self.iterator.clone(), args: Vec::new(), then: self };
        }
        match self.queue.pop_front() {
            None => NativeStep::Done(self.end),
            Some(value) => self.element(value, heap),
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

    fn element(mut self: Box<Self>, value: Value, heap: &mut Heap) -> NativeStep {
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
                    return self.close(heap);
                }
            }
            Mode::DisjointThis => {
                if heap.set_has(self.this, &value) {
                    return self.close(heap);
                }
            }
            Mode::KeepIfIn | Mode::RemoveIfIn | Mode::SubsetHas | Mode::DisjointHas => {
                self.stage = Stage::Has;
                self.current = value.clone();
                return NativeStep::Repeat { callee: self.has.clone(), this_arg: self.object.clone(), args: vec![value], then: self };
            }
        }
        self.step(heap)
    }
}

impl Turns for SetWalk {
    fn turn(mut self: Box<Self>, result: Value, heap: &mut Heap) -> NativeStep {
        match self.stage {
            Stage::Keys => {
                if !is_object(&result) {
                    return throw_step(heap, "keys() must return an object");
                }
                let next = resolve_get_prop(&result, "next", None, heap);
                if !is_callable_value(&next, heap) {
                    return throw_step(heap, "iterator.next is not a function");
                }
                self.iterator = result;
                self.next = next;
                self.iterating = true;
                self.step(heap)
            }
            Stage::Next => {
                let Value::Object(result_id) = result else {
                    return throw_step(heap, "iterator result is not an object");
                };
                if is_truthy(&heap.get_prop(result_id, "done")) {
                    return NativeStep::Done(self.end);
                }
                let value = normalize(heap.get_prop(result_id, "value"));
                self.element(value, heap)
            }
            Stage::Has => {
                let in_other = is_truthy(&result);
                let value = std::mem::replace(&mut self.current, Value::Undefined);
                match self.mode {
                    Mode::KeepIfIn if in_other && !heap.set_has(self.result, &value) => heap.set_add(self.result, value),
                    Mode::RemoveIfIn if in_other => {
                        if let Some(table) = heap.set_table_mut(self.result) {
                            table.delete(&value);
                        }
                    }
                    Mode::SubsetHas if !in_other => return NativeStep::Done(Value::Bool(false)),
                    Mode::DisjointHas if in_other => return NativeStep::Done(Value::Bool(false)),
                    _ => {}
                }
                self.step(heap)
            }
            Stage::Closing => NativeStep::Done(Value::Bool(false)),
        }
    }

    fn held(&self, out: &mut Vec<Value>) -> bool {
        out.extend([Value::Set(self.this), Value::Set(self.result), self.object.clone(), self.has.clone(), self.end.clone(), self.iterator.clone(), self.next.clone(), self.current.clone()]);
        out.extend(self.queue.iter().cloned());
        true
    }
}

/// IteratorClose for an early exit, then `then`.
pub(super) fn close_then(iterator: Value, then: Box<dyn FnOnce(&mut Heap) -> NativeStep>, heap: &mut Heap) -> NativeStep {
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

fn other_record(args: &[Value], heap: &mut Heap) -> Result<SetRecord, BuiltinError> {
    let other = args.get(1).cloned().unwrap_or(Value::Undefined);
    get_set_record(&other, heap).map_err(BuiltinError::Throw)
}


fn copy_of(this: usize, heap: &mut Heap) -> usize {
    let result = heap.alloc_set();
    for value in heap.set_values(this) {
        heap.set_add(result, value);
    }
    result
}

pub fn union(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let this = receiver(args, ctx.heap, "union")?;
    let record = other_record(args, ctx.heap)?;
    let result = copy_of(this, ctx.heap);
    let step = SetWalk::new(Mode::Add, this, result, &record, Value::Set(result)).over_keys(record.keys.clone());
    super::native_call::run(step, ctx.heap)
}

pub fn intersection(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let this = receiver(args, ctx.heap, "intersection")?;
    let record = other_record(args, ctx.heap)?;
    let result = ctx.heap.alloc_set();
    let step = if ctx.heap.set_size(this) as f64 <= record.size {
        SetWalk::new(Mode::KeepIfIn, this, result, &record, Value::Set(result)).over_snapshot(ctx.heap)
    } else {
        SetWalk::new(Mode::KeepIfThis, this, result, &record, Value::Set(result)).over_keys(record.keys.clone())
    };
    super::native_call::run(step, ctx.heap)
}

pub fn difference(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let this = receiver(args, ctx.heap, "difference")?;
    let record = other_record(args, ctx.heap)?;
    let result = copy_of(this, ctx.heap);
    let step = if ctx.heap.set_size(this) as f64 <= record.size {
        SetWalk::new(Mode::RemoveIfIn, this, result, &record, Value::Set(result)).over_snapshot(ctx.heap)
    } else {
        SetWalk::new(Mode::Remove, this, result, &record, Value::Set(result)).over_keys(record.keys.clone())
    };
    super::native_call::run(step, ctx.heap)
}

pub fn symmetric_difference(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let this = receiver(args, ctx.heap, "symmetricDifference")?;
    let record = other_record(args, ctx.heap)?;
    let result = copy_of(this, ctx.heap);
    let step = SetWalk::new(Mode::Toggle, this, result, &record, Value::Set(result)).over_keys(record.keys.clone());
    super::native_call::run(step, ctx.heap)
}

pub fn is_subset_of(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let this = receiver(args, ctx.heap, "isSubsetOf")?;
    let record = other_record(args, ctx.heap)?;
    if ctx.heap.set_size(this) as f64 > record.size {
        return Ok(Value::Bool(false));
    }
    let step = SetWalk::new(Mode::SubsetHas, this, this, &record, Value::Bool(true)).over_snapshot(ctx.heap);
    super::native_call::run(step, ctx.heap)
}

pub fn is_superset_of(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let this = receiver(args, ctx.heap, "isSupersetOf")?;
    let record = other_record(args, ctx.heap)?;
    if (ctx.heap.set_size(this) as f64) < record.size {
        return Ok(Value::Bool(false));
    }
    let step = SetWalk::new(Mode::SupersetHas, this, this, &record, Value::Bool(true)).over_keys(record.keys.clone());
    super::native_call::run(step, ctx.heap)
}

pub fn is_disjoint_from(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let this = receiver(args, ctx.heap, "isDisjointFrom")?;
    let record = other_record(args, ctx.heap)?;
    let step = if ctx.heap.set_size(this) as f64 <= record.size {
        SetWalk::new(Mode::DisjointHas, this, this, &record, Value::Bool(true)).over_snapshot(ctx.heap)
    } else {
        SetWalk::new(Mode::DisjointThis, this, this, &record, Value::Bool(true)).over_keys(record.keys.clone())
    };
    super::native_call::run(step, ctx.heap)
}
