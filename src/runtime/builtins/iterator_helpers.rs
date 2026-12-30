//! Iterator helpers: the lazy `Iterator.prototype.map`, `filter`, `take`,
//! `drop` and `flatMap`, and the consuming `reduce`, `toArray`, `forEach`,
//! `some`, `every` and `find`.
//!
//! A helper is an object whose hidden `__ih_*` slots hold its state. Its
//! `next` and `return` run as continuations of [`NativeStep`], so the
//! callbacks and the underlying iterator can be script.
use crate::runtime::JsStr;

use super::native_call::{self, NativeStep, Turns};
use super::set_methods::close_then;
use super::{BuiltinContext, BuiltinError, error, is_callable_value, is_truthy, to_number};
use crate::runtime::{Heap, Value};
use crate::vm::props::resolve_get_prop;

const MAP: i32 = 0;
const FILTER: i32 = 1;
const TAKE: i32 = 2;
const DROP: i32 = 3;
const FLAT_MAP: i32 = 4;
const CONCAT: i32 = 5;

const STARTED: i32 = 0;
const SUSPENDED: i32 = 1;
const COMPLETED: i32 = 2;

/// What `pull` does with the value it read.
const YIELD: i32 = 0;
const MAP_VALUE: i32 = 1;
const FILTER_VALUE: i32 = 2;
const DROP_AGAIN: i32 = 3;
const FLAT_MAP_VALUE: i32 = 4;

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

fn type_error_value(heap: &mut Heap, message: &str) -> Value {
    error::type_error(&[Value::String(JsStr::from(message.to_string()))], heap)
}

fn throw_range_error(heap: &mut Heap, message: &str) -> NativeStep {
    NativeStep::Throw(error::range_error(&[Value::String(JsStr::from(message.to_string()))], heap))
}

fn throw_type_error(heap: &mut Heap, message: &str) -> NativeStep {
    NativeStep::Throw(type_error_value(heap, message))
}

fn iter_result(heap: &mut Heap, value: Value, done: bool) -> Value {
    let id = heap.alloc_object();
    heap.set_prop(id, "value", value);
    heap.set_prop(id, "done", Value::Bool(done));
    Value::Object(id)
}

fn slot(heap: &Heap, id: usize, name: &str) -> Value {
    heap.get_prop(id, name)
}

fn slot_int(heap: &Heap, id: usize, name: &str) -> i32 {
    match heap.get_prop(id, name) {
        Value::Int(n) => n,
        _ => 0,
    }
}

fn slot_number(heap: &Heap, id: usize, name: &str) -> f64 {
    match heap.get_prop(id, name) {
        Value::Int(n) => f64::from(n),
        Value::Number(n) => n,
        _ => 0.0,
    }
}

fn complete(h: usize, heap: &mut Heap) {
    heap.set_prop(h, "__ih_state", Value::Int(COMPLETED));
}

/// The `Iterator.prototype` object, where the helper methods live.
fn iterator_prototype(heap: &Heap) -> Option<usize> {
    let Value::Object(ctor) = heap.intrinsic("Iterator") else {
        return None;
    };
    match heap.get_prop(ctor, "prototype") {
        Value::Object(proto) => Some(proto),
        _ => None,
    }
}

/// `%IteratorHelperPrototype%`, created on first use under a hidden slot of
/// `Iterator.prototype`.
fn helper_prototype(heap: &mut Heap) -> Option<usize> {
    let iterator_proto = iterator_prototype(heap)?;
    if let Value::Object(id) = heap.get_prop(iterator_proto, "__ih_proto") {
        return Some(id);
    }
    let id = heap.alloc_object_with_prototype(Some(iterator_proto));
    let next = super::resolve("Iterator", "helperNext")?;
    let ret = super::resolve("Iterator", "helperReturn")?;
    heap.set_prop(id, "next", Value::Builtin(next | heap.realm_tag()));
    heap.set_prop(id, "return", Value::Builtin(ret | heap.realm_tag()));
    heap.set_prop(id, "Symbol.toStringTag", Value::String(JsStr::from("Iterator Helper".to_string())));
    heap.set_prop(iterator_proto, "__ih_proto", Value::Object(id));
    Some(id)
}

fn make_helper(heap: &mut Heap, kind: i32, iterator: Value, next: Value, callback: Value, remaining: f64) -> Value {
    let proto = helper_prototype(heap);
    let id = heap.alloc_object_with_prototype(proto);
    heap.set_prop(id, "__ih_kind", Value::Int(kind));
    heap.set_prop(id, "__ih_iter", iterator);
    heap.set_prop(id, "__ih_next", next);
    heap.set_prop(id, "__ih_fn", callback);
    heap.set_prop(id, "__ih_state", Value::Int(STARTED));
    heap.set_prop(id, "__ih_running", Value::Bool(false));
    heap.set_prop(id, "__ih_count", Value::Int(0));
    heap.set_prop(id, "__ih_remaining", Value::Number(remaining));
    heap.set_prop(id, "__ih_inner", Value::Undefined);
    heap.set_prop(id, "__ih_inner_next", Value::Undefined);
    heap.set_prop(id, "__ih_index", Value::Int(0));
    Value::Object(id)
}

/// Reads the receiver's `next` once, as GetIteratorDirect does, and passes `state` on after it.
fn direct(this: Value, state: Vec<Value>, heap: &mut Heap, then: native_call::Resume) -> NativeStep {
    let mut held = vec![this.clone()];
    held.extend(state);
    native_call::get_with(this, "next", heap, held, then, |state, thrown, _| {
        let _ = state;
        NativeStep::Throw(thrown)
    })
}

fn receiver_object(args: &[Value], heap: &mut Heap, method: &str) -> Result<Value, BuiltinError> {
    let this = args.first().cloned().unwrap_or(Value::Undefined);
    if is_object(&this) {
        Ok(this)
    } else {
        Err(BuiltinError::Throw(type_error_value(
            heap,
            &format!("Iterator.prototype.{method} called on non-object"),
        )))
    }
}

/// Runs a step built from the receiver's close, which may call script.
fn run(step: NativeStep, heap: &mut Heap) -> Result<Value, BuiltinError> {
    native_call::run(step, heap)
}

/// Validates the callback (closing the receiver when it is bad), then
/// makes the helper of `kind`.
fn lazy(args: &[Value], ctx: &mut BuiltinContext, method: &str, kind: i32) -> Result<Value, BuiltinError> {
    let this = receiver_object(args, ctx.heap, method)?;
    let callback = args.get(1).cloned().unwrap_or(Value::Undefined);
    if !is_callable_value(&callback, ctx.heap) {
        let step = close_then(
            this,
            Box::new(move |heap: &mut Heap| throw_type_error(heap, "Iterator helper callback is not a function")),
            ctx.heap,
        );
        return run(step, ctx.heap);
    }
    let step = direct(this, vec![callback, Value::Int(kind)], ctx.heap, |state, next, heap| {
        let kind = match hold(&state, 2) {
            Value::Int(kind) => kind,
            _ => MAP,
        };
        NativeStep::Done(make_helper(heap, kind, hold(&state, 0), next, hold(&state, 1), 0.0))
    });
    run(step, ctx.heap)
}

/// `take` and `drop`: the limit must be a non-negative number.
fn limited(args: &[Value], ctx: &mut BuiltinContext, method: &str, kind: i32) -> Result<Value, BuiltinError> {
    let this = receiver_object(args, ctx.heap, method)?;
    let limit = args.get(1).cloned().unwrap_or(Value::Undefined);
    let state = vec![this, Value::Int(kind)];
    let step = match super::resolve("Type", "Number") {
        Some(number) if is_object(&limit) => NativeStep::try_with(Value::Builtin(number), Value::Undefined, vec![limit], state, limit_known, limit_failed),
        _ if matches!(limit, Value::Symbol(_) | Value::BigInt(_)) => {
            let thrown = type_error_value(ctx.heap, "Cannot convert limit to a number");
            native_call::close_iterator(hold(&state, 0), thrown, ctx.heap)
        }
        _ => {
            let number = Value::Number(to_number(&limit));
            limit_known(state, number, ctx.heap)
        }
    };
    run(step, ctx.heap)
}

fn limit_failed(state: Vec<Value>, thrown: Value, heap: &mut Heap) -> NativeStep {
    native_call::close_iterator(hold(&state, 0), thrown, heap)
}

fn limit_known(state: Vec<Value>, number: Value, heap: &mut Heap) -> NativeStep {
    let number = to_number(&number);
    let this = hold(&state, 0);
    let number = if number.is_nan() { number } else { number.trunc() };
    if number.is_nan() || number < 0.0 || (number.is_finite() && number > 9007199254740991.0) {
        return close_then(this, Box::new(move |heap: &mut Heap| throw_range_error(heap, "Iterator helper limit must be a non-negative number")), heap);
    }
    direct(this, vec![Value::Number(number.trunc()), hold(&state, 1)], heap, |state, next, heap| {
        let kind = match hold(&state, 2) {
            Value::Int(kind) => kind,
            _ => TAKE,
        };
        NativeStep::Done(make_helper(heap, kind, hold(&state, 0), next, Value::Undefined, slot_f(&state, 1)))
    })
}

fn slot_f(state: &[Value], at: usize) -> f64 {
    match state.get(at) {
        Some(Value::Number(n)) => *n,
        Some(Value::Int(n)) => f64::from(*n),
        _ => 0.0,
    }
}

pub fn map(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    lazy(args, ctx, "map", MAP)
}

pub fn filter(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    lazy(args, ctx, "filter", FILTER)
}

pub fn flat_map(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    lazy(args, ctx, "flatMap", FLAT_MAP)
}

pub fn take(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    limited(args, ctx, "take", TAKE)
}

pub fn drop_elements(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    limited(args, ctx, "drop", DROP)
}

fn helper_of(args: &[Value], heap: &mut Heap, method: &str) -> Result<usize, BuiltinError> {
    match args.first() {
        Some(Value::Object(id)) if matches!(heap.get_prop(*id, "__ih_kind"), Value::Int(_)) => Ok(*id),
        _ => Err(BuiltinError::Throw(type_error_value(heap, &format!("%IteratorHelperPrototype%.{method} called on incompatible receiver")))),
    }
}

fn is_running(heap: &Heap, h: usize) -> bool {
    matches!(heap.get_prop(h, "__ih_running"), Value::Bool(true))
}

fn set_running(heap: &mut Heap, h: usize, on: bool) {
    heap.set_prop(h, "__ih_running", Value::Bool(on));
}

/// Ends the helper's turn when `step` is its last.
fn leave(h: usize, heap: &mut Heap, step: NativeStep) -> NativeStep {
    if h != usize::MAX && matches!(step, NativeStep::Done(_) | NativeStep::Throw(_)) {
        set_running(heap, h, false);
    }
    step
}

fn settled(state: &[Value], heap: &mut Heap, body: impl FnOnce(&mut Heap) -> NativeStep) -> NativeStep {
    let h = helper_in(state);
    let step = body(heap);
    leave(h, heap, step)
}

fn reentered(heap: &mut Heap, method: &str) -> BuiltinError {
    BuiltinError::Throw(type_error_value(heap, &format!("Iterator helper {method} called while it is running")))
}

pub fn helper_next(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let h = helper_of(args, ctx.heap, "next")?;
    if is_running(ctx.heap, h) {
        return Err(reentered(ctx.heap, "next"));
    }
    set_running(ctx.heap, h, true);
    let step = step(h, ctx.heap);
    let step = leave(h, ctx.heap, step);
    run(step, ctx.heap)
}

pub fn helper_return(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let h = helper_of(args, ctx.heap, "return")?;
    let heap = &mut *ctx.heap;
    if is_running(heap, h) {
        return Err(reentered(heap, "return"));
    }
    let state = slot_int(heap, h, "__ih_state");
    if state == COMPLETED {
        let result = iter_result(heap, Value::Undefined, true);
        return Ok(result);
    }
    if state == SUSPENDED {
        set_running(heap, h, true);
    }
    complete(h, heap);
    let outer = slot(heap, h, "__ih_iter");
    let inner = slot(heap, h, "__ih_inner");
    let mut open = vec![Value::Object(h), outer];
    if matches!(slot_int(heap, h, "__ih_kind"), FLAT_MAP | CONCAT) && !matches!(inner, Value::Undefined) {
        open.push(inner);
    }
    let step = close_all(open, heap);
    let step = leave(h, heap, step);
    run(step, ctx.heap)
}

/// `IteratorClose` on each iterator in `open` after the helper, the last first, then the done result.
fn close_all(mut open: Vec<Value>, heap: &mut Heap) -> NativeStep {
    let Some(iterator) = (open.len() > 1).then(|| open.pop()).flatten() else {
        return settled(&open, heap, |heap| NativeStep::Done(iter_result(heap, Value::Undefined, true)));
    };
    if matches!(iterator, Value::Undefined) {
        return close_all(open, heap);
    }
    let mut state = open;
    state.push(iterator.clone());
    native_call::get_with(iterator, "return", heap, state, closing_method, raised)
}

fn closing_method(mut state: Vec<Value>, method: Value, heap: &mut Heap) -> NativeStep {
    let iterator = state.pop().unwrap_or(Value::Undefined);
    if matches!(method, Value::Undefined | Value::Null) {
        return close_all(state, heap);
    }
    NativeStep::try_with(method, iterator, Vec::new(), state, |state, result, heap| {
        if !is_object(&result) {
            return settled(&state, heap, |heap| throw_type_error(heap, "iterator return result is not an object"));
        }
        close_all(state, heap)
    }, raised)
}

fn raised(state: Vec<Value>, thrown: Value, heap: &mut Heap) -> NativeStep {
    settled(&state, heap, |_| NativeStep::Throw(thrown))
}

/// Produces the helper's next result.
fn step(h: usize, heap: &mut Heap) -> NativeStep {
    if slot_int(heap, h, "__ih_state") == COMPLETED {
        return NativeStep::Done(iter_result(heap, Value::Undefined, true));
    }
    heap.set_prop(h, "__ih_state", Value::Int(SUSPENDED));
    match slot_int(heap, h, "__ih_kind") {
        MAP => pull(h, heap, MAP_VALUE),
        FILTER => pull(h, heap, FILTER_VALUE),
        TAKE => take_step(h, heap),
        DROP => drop_step(h, heap),
        CONCAT => concat_step(h, heap),
        _ => flat_map_step(h, heap),
    }
}

fn hold(state: &[Value], at: usize) -> Value {
    state.get(at).cloned().unwrap_or(Value::Undefined)
}

fn helper_in(state: &[Value]) -> usize {
    match state.first() {
        Some(Value::Object(h)) => *h,
        _ => usize::MAX,
    }
}

/// Calls `next` on the underlying iterator. A done result completes the
/// helper; otherwise `after` says what happens to the value.
fn pull(h: usize, heap: &mut Heap, after: i32) -> NativeStep {
    let iterator = slot(heap, h, "__ih_iter");
    let next = slot(heap, h, "__ih_next");
    pull_from(h, iterator, next, after, false, heap)
}

/// Like `pull` on any iterator; `inner` says it is the one a `flatMap` is flattening.
fn pull_from(h: usize, iterator: Value, next: Value, after: i32, inner: bool, heap: &mut Heap) -> NativeStep {
    if !is_callable_value(&next, heap) {
        let thrown = type_error_value(heap, "iterator.next is not a function");
        return pull_threw(vec![Value::Object(h), Value::Int(after), Value::Bool(inner)], thrown, heap);
    }
    if super::iterator::is_native_next(&next)
        && let Some(value) = super::iterator::quick_step(&iterator, heap)
    {
        let state = vec![Value::Object(h), Value::Int(after), Value::Bool(inner)];
        let value = if matches!(hold(&state, 1), Value::Int(DROP_AGAIN)) { Value::Undefined } else { value };
        return arrived(state, value, heap);
    }
    NativeStep::try_with(next, iterator, Vec::new(), vec![Value::Object(h), Value::Int(after), Value::Bool(inner)], |state, result, heap| {
        if !matches!(result, Value::Object(_)) {
            return pull_threw(state, type_error_value(heap, "iterator result is not an object"), heap);
        }
        let mut held = state;
        held.push(result.clone());
        native_call::get_with(result, "done", heap, held, |state, done, heap| {
            let h = helper_in(&state);
            if is_truthy(&done) {
                return settled(&state, heap, |heap| {
                    if matches!(hold(&state, 2), Value::Bool(true)) {
                        heap.set_prop(h, "__ih_inner", Value::Undefined);
                        return if slot_int(heap, h, "__ih_kind") == CONCAT { concat_step(h, heap) } else { flat_map_step(h, heap) };
                    }
                    complete(h, heap);
                    NativeStep::Done(iter_result(heap, Value::Undefined, true))
                });
            }
            if matches!(hold(&state, 1), Value::Int(DROP_AGAIN)) {
                return arrived(state[..3].to_vec(), Value::Undefined, heap);
            }
            native_call::get_with(hold(&state, 3), "value", heap, state[..3].to_vec(), arrived, pull_threw)
        }, pull_threw)
    }, pull_threw)
}

fn pull_threw(state: Vec<Value>, thrown: Value, heap: &mut Heap) -> NativeStep {
    let h = helper_in(&state);
    if matches!(hold(&state, 2), Value::Bool(true)) {
        let outer = slot(heap, h, "__ih_iter");
        return close_and_throw(h, outer, thrown, heap);
    }
    complete(h, heap);
    settled(&state, heap, |_| NativeStep::Throw(thrown))
}

fn arrived(state: Vec<Value>, value: Value, heap: &mut Heap) -> NativeStep {
    let h = helper_in(&state);
    settled(&state, heap, |heap| match hold(&state, 1) {
        Value::Int(MAP_VALUE) => map_value(h, value, heap),
        Value::Int(FILTER_VALUE) => filter_value(h, value, heap),
        Value::Int(DROP_AGAIN) => drop_step(h, heap),
        Value::Int(FLAT_MAP_VALUE) => flat_map_value(h, value, heap),
        _ => NativeStep::Done(iter_result(heap, value, false)),
    })
}

/// On a throw from the callback: complete the helper, close the underlying
/// iterator, and rethrow.
fn close_and_throw(h: usize, iterator: Value, thrown: Value, heap: &mut Heap) -> NativeStep {
    complete(h, heap);
    close_throwing(vec![Value::Object(h), thrown], iterator, heap)
}

/// `IteratorClose` of `iterator` after a throw, which is what comes out whatever `return` does.
/// `state` is `[helper, thrown]`.
fn close_throwing(state: Vec<Value>, iterator: Value, heap: &mut Heap) -> NativeStep {
    if matches!(iterator, Value::Undefined) {
        return rethrown(state, Value::Undefined, heap);
    }
    native_call::get_with(iterator.clone(), "return", heap, {
        let mut state = state;
        state.push(iterator);
        state
    }, |mut state, method, heap| {
        let iterator = state.pop().unwrap_or(Value::Undefined);
        if matches!(method, Value::Undefined | Value::Null) {
            return rethrown(state, Value::Undefined, heap);
        }
        NativeStep::try_with(method, iterator, Vec::new(), state, rethrown, rethrown)
    }, rethrown)
}

fn rethrown(state: Vec<Value>, _: Value, heap: &mut Heap) -> NativeStep {
    settled(&state, heap, |_| NativeStep::Throw(hold(&state, 1)))
}

/// `[helper, iterator, count]` and the callback's throw.
fn callback_threw(state: Vec<Value>, thrown: Value, heap: &mut Heap) -> NativeStep {
    close_and_throw(helper_in(&state), hold(&state, 1), thrown, heap)
}

fn counted(state: &[Value], heap: &mut Heap) -> usize {
    let h = helper_in(state);
    if let Value::Int(count) = hold(state, 2) {
        heap.set_prop(h, "__ih_count", Value::Int(count + 1));
    }
    h
}

fn map_value(h: usize, value: Value, heap: &mut Heap) -> NativeStep {
    let callback = slot(heap, h, "__ih_fn");
    let count = slot_int(heap, h, "__ih_count");
    let iterator = slot(heap, h, "__ih_iter");
    NativeStep::try_with(
        callback,
        Value::Undefined,
        vec![value, Value::Int(count)],
        vec![Value::Object(h), iterator, Value::Int(count)],
        |state, mapped, heap| {
            counted(&state, heap);
            settled(&state, heap, |heap| NativeStep::Done(iter_result(heap, mapped, false)))
        },
        callback_threw,
    )
}

fn filter_value(h: usize, value: Value, heap: &mut Heap) -> NativeStep {
    let callback = slot(heap, h, "__ih_fn");
    let count = slot_int(heap, h, "__ih_count");
    let iterator = slot(heap, h, "__ih_iter");
    NativeStep::try_with(
        callback,
        Value::Undefined,
        vec![value.clone(), Value::Int(count)],
        vec![Value::Object(h), iterator, Value::Int(count), value],
        |state, selected, heap| {
            let h = counted(&state, heap);
            settled(&state, heap, |heap| {
                if is_truthy(&selected) {
                    NativeStep::Done(iter_result(heap, hold(&state, 3), false))
                } else {
                    step(h, heap)
                }
            })
        },
        callback_threw,
    )
}

fn take_step(h: usize, heap: &mut Heap) -> NativeStep {
    let remaining = slot_number(heap, h, "__ih_remaining");
    if remaining <= 0.0 {
        complete(h, heap);
        let iterator = slot(heap, h, "__ih_iter");
        return close_all(vec![Value::Object(h), iterator], heap);
    }
    if remaining.is_finite() {
        heap.set_prop(h, "__ih_remaining", Value::Number(remaining - 1.0));
    }
    pull(h, heap, YIELD)
}

fn drop_step(h: usize, heap: &mut Heap) -> NativeStep {
    let remaining = slot_number(heap, h, "__ih_remaining");
    if remaining > 0.0 {
        if remaining.is_finite() {
            heap.set_prop(h, "__ih_remaining", Value::Number(remaining - 1.0));
        }
        return pull(h, heap, DROP_AGAIN);
    }
    pull(h, heap, YIELD)
}

fn flat_map_step(h: usize, heap: &mut Heap) -> NativeStep {
    let inner = slot(heap, h, "__ih_inner");
    if !matches!(inner, Value::Undefined) {
        let inner_next = slot(heap, h, "__ih_inner_next");
        return pull_from(h, inner, inner_next, YIELD, true, heap);
    }
    pull(h, heap, FLAT_MAP_VALUE)
}

fn flat_map_value(h: usize, value: Value, heap: &mut Heap) -> NativeStep {
    let callback = slot(heap, h, "__ih_fn");
    let count = slot_int(heap, h, "__ih_count");
    let outer = slot(heap, h, "__ih_iter");
    NativeStep::try_with(
        callback,
        Value::Undefined,
        vec![value, Value::Int(count)],
        vec![Value::Object(h), outer, Value::Int(count)],
        |state, mapped, heap| {
            let h = counted(&state, heap);
            settled(&state, heap, |heap| flattenable(h, hold(&state, 1), mapped, heap))
        },
        callback_threw,
    )
}

/// GetIteratorFlattenable for `flatMap`: the mapped value must be an object,
/// and its `Symbol.iterator` (when it has one) supplies the inner iterator.
fn flattenable(h: usize, outer: Value, mapped: Value, heap: &mut Heap) -> NativeStep {
    if !is_object(&mapped) {
        return close_and_throw(h, outer, type_error_value(heap, "flatMap mapper must return an object"), heap);
    }
    native_call::get_with(mapped.clone(), "Symbol.iterator", heap, vec![Value::Object(h), outer, mapped], |state, method, heap| {
        let mapped = hold(&state, 2);
        if matches!(method, Value::Undefined | Value::Null) {
            return adopt_inner(state[..2].to_vec(), mapped, heap);
        }
        NativeStep::try_with(method, mapped, Vec::new(), state[..2].to_vec(), |state, iterator, heap| {
            if !is_object(&iterator) {
                let (h, outer) = (helper_in(&state), hold(&state, 1));
                return close_and_throw(h, outer, type_error_value(heap, "flatMap inner iterator is not an object"), heap);
            }
            adopt_inner(state, iterator, heap)
        }, callback_threw)
    }, callback_threw)
}

/// `state` is `[helper, outer]`.
fn adopt_inner(mut state: Vec<Value>, iterator: Value, heap: &mut Heap) -> NativeStep {
    state.push(iterator.clone());
    native_call::get_with(iterator, "next", heap, state, |state, next, heap| {
        let h = helper_in(&state);
        settled(&state, heap, |heap| {
            heap.set_prop(h, "__ih_inner", hold(&state, 2));
            heap.set_prop(h, "__ih_inner_next", next);
            flat_map_step(h, heap)
        })
    }, callback_threw)
}

/// What a consuming method does with each value.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
enum Op {
    Reduce = 0,
    ToArray = 1,
    ForEach = 2,
    Some = 3,
    Every = 4,
    Find = 5,
}

enum Stage {
    Next,
    Done,
    Value,
    Callback,
    /// Reading `return` after the answer is known.
    ReturnMethod,
    /// Waiting for `return()` after the answer is known.
    Closing,
}

/// A consuming method on its way, as a continuation: everything it holds is in these fields.
struct Consuming {
    op: Op,
    stage: Stage,
    iterator: Value,
    next: Value,
    callback: Value,
    accumulator: Option<Value>,
    items: Vec<Value>,
    index: usize,
    /// The result object being read, then the value being handled.
    current: Value,
    answer: Value,
}

impl Consuming {
    fn again(mut self: Box<Self>, heap: &mut Heap) -> NativeStep {
        if super::iterator::is_native_next(&self.next) {
            if self.op == Op::ToArray {
                while let Some(value) = super::iterator::quick_step(&self.iterator, heap) {
                    self.items.push(value);
                }
            } else if let Some(value) = super::iterator::quick_step(&self.iterator, heap) {
                self.stage = Stage::Value;
                return self.turn(value, heap);
            }
        }
        self.stage = Stage::Next;
        NativeStep::Repeat { callee: self.next.clone(), this_arg: self.iterator.clone(), args: Vec::new(), then: self }
    }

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

    fn call(mut self: Box<Self>, args: Vec<Value>) -> NativeStep {
        self.stage = Stage::Callback;
        NativeStep::Repeat { callee: self.callback.clone(), this_arg: Value::Undefined, args, then: self }
    }

    fn finish(self: Box<Self>, heap: &mut Heap) -> NativeStep {
        match self.op {
            Op::Reduce => match self.accumulator {
                Some(result) => NativeStep::Done(result),
                None => throw_type_error(heap, "Reduce of empty iterator with no initial value"),
            },
            Op::ToArray => {
                let id = heap.alloc_array();
                heap.array_splice(id, self.items);
                NativeStep::Done(Value::Array(id))
            }
            Op::ForEach => NativeStep::Done(Value::Undefined),
            Op::Some => NativeStep::Done(Value::Bool(false)),
            Op::Every => NativeStep::Done(Value::Bool(true)),
            Op::Find => NativeStep::Done(Value::Undefined),
        }
    }

    /// Closes the iterator because the answer is known.
    fn close(mut self: Box<Self>, answer: Value, heap: &mut Heap) -> NativeStep {
        self.answer = answer;
        let iterator = self.iterator.clone();
        self.stage = Stage::ReturnMethod;
        if let Some((callee, args)) = native_call::proxy_get(&iterator, "return", heap) {
            return NativeStep::Repeat { callee, this_arg: Value::Undefined, args, then: self };
        }
        match native_call::getter_of(&iterator, "return", heap) {
            Some(getter) => NativeStep::Repeat { callee: getter, this_arg: iterator, args: Vec::new(), then: self },
            None => {
                let method = resolve_get_prop(&iterator, "return", None, heap);
                self.turn(method, heap)
            }
        }
    }
}

impl Turns for Consuming {
    fn turn(mut self: Box<Self>, result: Value, heap: &mut Heap) -> NativeStep {
        match self.stage {
            Stage::Next => {
                if !matches!(result, Value::Object(_)) {
                    return throw_type_error(heap, "iterator result is not an object");
                }
                self.current = result;
                self.read("done", Stage::Done, heap)
            }
            Stage::Done => {
                if is_truthy(&result) {
                    return self.finish(heap);
                }
                self.read("value", Stage::Value, heap)
            }
            Stage::Value => {
                let index = Value::Int(self.index as i32);
                match self.op {
                    Op::ToArray => {
                        self.items.push(result);
                        self.again(heap)
                    }
                    Op::Reduce => match self.accumulator.take() {
                        None => {
                            self.accumulator = Some(result);
                            self.index += 1;
                            self.again(heap)
                        }
                        Some(previous) => self.call(vec![previous, result, index]),
                    },
                    _ => {
                        self.current = result.clone();
                        self.call(vec![result, index])
                    }
                }
            }
            Stage::Callback => {
                let element = std::mem::replace(&mut self.current, Value::Undefined);
                self.index += 1;
                match self.op {
                    Op::Reduce => {
                        self.accumulator = Some(result);
                        self.again(heap)
                    }
                    Op::Some if is_truthy(&result) => self.close(Value::Bool(true), heap),
                    Op::Every if !is_truthy(&result) => self.close(Value::Bool(false), heap),
                    Op::Find if is_truthy(&result) => self.close(element, heap),
                    _ => self.again(heap),
                }
            }
            Stage::ReturnMethod => {
                if matches!(result, Value::Undefined | Value::Null) {
                    return NativeStep::Done(self.answer);
                }
                self.stage = Stage::Closing;
                NativeStep::Repeat { callee: result, this_arg: self.iterator.clone(), args: Vec::new(), then: self }
            }
            Stage::Closing if !is_object(&result) => throw_type_error(heap, "iterator return result is not an object"),
            Stage::Closing => NativeStep::Done(self.answer),
        }
    }

    fn catches(&self) -> bool {
        true
    }

    fn caught(self: Box<Self>, thrown: Value, heap: &mut Heap) -> NativeStep {
        match self.stage {
            Stage::Callback => native_call::close_iterator(self.iterator, thrown, heap),
            _ => NativeStep::Throw(thrown),
        }
    }

    fn held(&self, out: &mut Vec<Value>) -> bool {
        out.extend([self.iterator.clone(), self.next.clone(), self.callback.clone(), self.current.clone(), self.answer.clone()]);
        out.extend(self.accumulator.iter().cloned());
        out.extend(self.items.iter().cloned());
        true
    }
}

/// Validates the receiver and callback, then runs the consuming loop.
fn consumer(args: &[Value], ctx: &mut BuiltinContext, method: &str, op: Op) -> Result<Value, BuiltinError> {
    let this = receiver_object(args, ctx.heap, method)?;
    let callback = if op == Op::ToArray { Value::Undefined } else { args.get(1).cloned().unwrap_or(Value::Undefined) };
    if op != Op::ToArray && !is_callable_value(&callback, ctx.heap) {
        let step = close_then(
            this,
            Box::new(move |heap: &mut Heap| throw_type_error(heap, "Iterator helper callback is not a function")),
            ctx.heap,
        );
        return run(step, ctx.heap);
    }
    let accumulator = (op == Op::Reduce && args.len() >= 3).then(|| args[2].clone());
    let mut state = vec![callback, Value::Int(op as i32), Value::Bool(accumulator.is_some())];
    state.extend(accumulator);
    run(direct(this, state, ctx.heap, begin_consuming), ctx.heap)
}

fn begin_consuming(state: Vec<Value>, next: Value, heap: &mut Heap) -> NativeStep {
    let op = match hold(&state, 2) {
        Value::Int(0) => Op::Reduce,
        Value::Int(1) => Op::ToArray,
        Value::Int(2) => Op::ForEach,
        Value::Int(3) => Op::Some,
        Value::Int(4) => Op::Every,
        _ => Op::Find,
    };
    let accumulator = matches!(hold(&state, 3), Value::Bool(true)).then(|| hold(&state, 4));
    let walk = Box::new(Consuming {
        op,
        stage: Stage::Next,
        iterator: hold(&state, 0),
        next,
        callback: hold(&state, 1),
        accumulator,
        items: Vec::new(),
        index: 0,
        current: Value::Undefined,
        answer: Value::Undefined,
    });
    walk.again(heap)
}

pub fn reduce(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    consumer(args, ctx, "reduce", Op::Reduce)
}

pub fn to_array(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    consumer(args, ctx, "toArray", Op::ToArray)
}

pub fn for_each(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    consumer(args, ctx, "forEach", Op::ForEach)
}

pub fn some(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    consumer(args, ctx, "some", Op::Some)
}

pub fn every(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    consumer(args, ctx, "every", Op::Every)
}

pub fn find(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    consumer(args, ctx, "find", Op::Find)
}

/// `Iterator.concat(...items)`: every item must be an object with a `Symbol.iterator` method,
/// which is read now and called when the iteration gets to it.
pub fn concat(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let items = ctx.heap.alloc_array();
    ctx.heap.array_push_values(items, args);
    let list = ctx.heap.alloc_array();
    let step = concat_item(vec![Value::Array(list), Value::Array(items), Value::Int(0)], ctx.heap);
    run(step, ctx.heap)
}

fn concat_item(state: Vec<Value>, heap: &mut Heap) -> NativeStep {
    let (Value::Array(items), Value::Int(at)) = (hold(&state, 1), hold(&state, 2)) else {
        return throw_type_error(heap, "Iterator.concat state lost");
    };
    let Some(item) = heap.array_elements(items).and_then(|all| all.get(at as usize)).cloned() else {
        let Value::Array(list) = hold(&state, 0) else { return throw_type_error(heap, "Iterator.concat state lost") };
        let helper = make_helper(heap, CONCAT, Value::Undefined, Value::Undefined, Value::Undefined, 0.0);
        if let Value::Object(h) = helper {
            heap.set_prop(h, "__ih_list", Value::Array(list));
        }
        return NativeStep::Done(helper);
    };
    if !is_object(&item) {
        return throw_type_error(heap, "Iterator.concat requires objects");
    }
    let mut held = state;
    held.push(item.clone());
    native_call::get_with(item, "Symbol.iterator", heap, held, |mut state, method, heap| {
        let item = state.pop().unwrap_or(Value::Undefined);
        if !is_callable_value(&method, heap) {
            return throw_type_error(heap, "Iterator.concat item is not iterable");
        }
        if let Value::Array(list) = hold(&state, 0) {
            heap.array_push_values(list, &[item, method]);
        }
        if let Value::Int(at) = hold(&state, 2) {
            state[2] = Value::Int(at + 1);
        }
        concat_item(state, heap)
    }, |_, thrown, _| NativeStep::Throw(thrown))
}

/// Opens the next item's iterator when the one before it ran out.
fn concat_step(h: usize, heap: &mut Heap) -> NativeStep {
    let inner = slot(heap, h, "__ih_inner");
    if !matches!(inner, Value::Undefined) {
        let inner_next = slot(heap, h, "__ih_inner_next");
        return pull_from(h, inner, inner_next, YIELD, true, heap);
    }
    let (Value::Array(list), at) = (slot(heap, h, "__ih_list"), slot_int(heap, h, "__ih_index") as usize) else {
        complete(h, heap);
        return NativeStep::Done(iter_result(heap, Value::Undefined, true));
    };
    let Some(pair) = heap.array_elements(list).and_then(|all| all.get(at * 2..at * 2 + 2)).map(<[Value]>::to_vec) else {
        complete(h, heap);
        return NativeStep::Done(iter_result(heap, Value::Undefined, true));
    };
    heap.set_prop(h, "__ih_index", Value::Int(at as i32 + 1));
    NativeStep::try_with(pair[1].clone(), pair[0].clone(), Vec::new(), vec![Value::Object(h)], |state, iterator, heap| {
        let h = helper_in(&state);
        if !is_object(&iterator) {
            complete(h, heap);
            return settled(&state, heap, |heap| throw_type_error(heap, "Iterator.concat iterator is not an object"));
        }
        native_call::get_with(iterator.clone(), "next", heap, vec![Value::Object(h), iterator], |state, next, heap| {
            let h = helper_in(&state);
            settled(&state, heap, |heap| {
                heap.set_prop(h, "__ih_inner", hold(&state, 1));
                heap.set_prop(h, "__ih_inner_next", next);
                concat_step(h, heap)
            })
        }, concat_failed)
    }, concat_failed)
}

fn concat_failed(state: Vec<Value>, thrown: Value, heap: &mut Heap) -> NativeStep {
    complete(helper_in(&state), heap);
    settled(&state, heap, |_| NativeStep::Throw(thrown))
}
