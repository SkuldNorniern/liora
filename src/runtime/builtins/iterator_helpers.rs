//! Iterator helpers: the lazy `Iterator.prototype.map`, `filter`, `take`,
//! `drop` and `flatMap`, and the consuming `reduce`, `toArray`, `forEach`,
//! `some`, `every` and `find`.
//!
//! A helper is an object whose hidden `__ih_*` slots hold its state. Its
//! `next` and `return` run as continuations of [`NativeStep`], so the
//! callbacks and the underlying iterator can be script.
use crate::runtime::JsStr;

use std::cell::RefCell;
use std::rc::Rc;

use super::native_call::{self, NativeStep};
use super::set_methods::close_then;
use super::{BuiltinContext, BuiltinError, error, is_callable_value, is_truthy, to_number};
use crate::runtime::{Heap, Value};
use crate::vm::props::resolve_get_prop;

const MAP: i32 = 0;
const FILTER: i32 = 1;
const TAKE: i32 = 2;
const DROP: i32 = 3;
const FLAT_MAP: i32 = 4;

const STARTED: i32 = 0;
const COMPLETED: i32 = 2;

type Cont = Box<dyn FnOnce(&mut Heap) -> NativeStep>;
type Body = Rc<dyn Fn(Value, usize, Value, Cont, &mut Heap) -> NativeStep>;
type Finish = Rc<dyn Fn(&mut Heap) -> NativeStep>;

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
    heap.set_prop(id, "next", Value::Builtin(next));
    heap.set_prop(id, "return", Value::Builtin(ret));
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
    heap.set_prop(id, "__ih_count", Value::Int(0));
    heap.set_prop(id, "__ih_remaining", Value::Number(remaining));
    heap.set_prop(id, "__ih_inner", Value::Undefined);
    heap.set_prop(id, "__ih_inner_next", Value::Undefined);
    Value::Object(id)
}

/// The receiver's `next` method, read once as the spec's GetIteratorDirect does.
fn direct(this: &Value, heap: &mut Heap) -> (Value, Value) {
    let next = resolve_get_prop(this, "next", None, heap);
    (this.clone(), next)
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
    let (iterator, next) = direct(&this, ctx.heap);
    Ok(make_helper(ctx.heap, kind, iterator, next, callback, 0.0))
}

/// `take` and `drop`: the limit must be a non-negative number.
fn limited(args: &[Value], ctx: &mut BuiltinContext, method: &str, kind: i32) -> Result<Value, BuiltinError> {
    let this = receiver_object(args, ctx.heap, method)?;
    let number = to_number(&args.get(1).cloned().unwrap_or(Value::Undefined));
    if number.is_nan() || number < 0.0 {
        let step = close_then(
            this,
            Box::new(move |heap: &mut Heap| throw_type_error(heap, "Iterator helper limit must be a non-negative number")),
            ctx.heap,
        );
        return run(step, ctx.heap);
    }
    let limit = number.trunc();
    let (iterator, next) = direct(&this, ctx.heap);
    Ok(make_helper(ctx.heap, kind, iterator, next, Value::Undefined, limit))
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

pub fn helper_next(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let h = helper_of(args, ctx.heap, "next")?;
    let step = step(h, ctx.heap);
    run(step, ctx.heap)
}

pub fn helper_return(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let h = helper_of(args, ctx.heap, "return")?;
    let heap = &mut *ctx.heap;
    if slot_int(heap, h, "__ih_state") == COMPLETED {
        let result = iter_result(heap, Value::Undefined, true);
        return Ok(result);
    }
    complete(h, heap);
    let outer = slot(heap, h, "__ih_iter");
    let inner = slot(heap, h, "__ih_inner");
    let step = if slot_int(heap, h, "__ih_kind") == FLAT_MAP && !matches!(inner, Value::Undefined) {
        close_then(
            inner,
            Box::new(move |heap: &mut Heap| {
                close_then(outer, Box::new(|heap: &mut Heap| NativeStep::Done(iter_result(heap, Value::Undefined, true))), heap)
            }),
            heap,
        )
    } else {
        close_then(outer, Box::new(|heap: &mut Heap| NativeStep::Done(iter_result(heap, Value::Undefined, true))), heap)
    };
    run(step, ctx.heap)
}

/// Produces the helper's next result.
fn step(h: usize, heap: &mut Heap) -> NativeStep {
    if slot_int(heap, h, "__ih_state") == COMPLETED {
        return NativeStep::Done(iter_result(heap, Value::Undefined, true));
    }
    match slot_int(heap, h, "__ih_kind") {
        MAP => pull(h, heap, Box::new(move |value, heap| map_value(h, value, heap))),
        FILTER => pull(h, heap, Box::new(move |value, heap| filter_value(h, value, heap))),
        TAKE => take_step(h, heap),
        DROP => drop_step(h, heap),
        _ => flat_map_step(h, heap),
    }
}

/// Calls `next` on the underlying iterator. A done result completes the
/// helper; otherwise `k` gets the value.
fn pull(h: usize, heap: &mut Heap, k: Box<dyn FnOnce(Value, &mut Heap) -> NativeStep>) -> NativeStep {
    let iterator = slot(heap, h, "__ih_iter");
    let next = slot(heap, h, "__ih_next");
    NativeStep::Call {
        callee: next,
        this_arg: iterator,
        args: Vec::new(),
        then: Box::new(move |result, heap| {
            let Value::Object(result_id) = result else {
                complete(h, heap);
                return throw_type_error(heap, "iterator result is not an object");
            };
            let result = Value::Object(result_id);
            let on_throw: native_call::AbruptFn = Rc::new(move |heap, thrown| {
                complete(h, heap);
                NativeStep::Throw(thrown)
            });
            let value_throw = on_throw.clone();
            native_call::get_step(
                result.clone(),
                "done",
                heap,
                Box::new(move |done, heap| {
                    if is_truthy(&done) {
                        complete(h, heap);
                        return NativeStep::Done(iter_result(heap, Value::Undefined, true));
                    }
                    native_call::get_step(result, "value", heap, Box::new(move |value, heap| k(value, heap)), value_throw)
                }),
                on_throw,
            )
        }),
    }
}

/// On a throw from the callback: complete the helper, close the underlying
/// iterator, and rethrow.
fn close_and_throw(h: usize, iterator: Value, thrown: Value, heap: &mut Heap) -> NativeStep {
    complete(h, heap);
    close_then(iterator, Box::new(move |_: &mut Heap| NativeStep::Throw(thrown)), heap)
}

fn map_value(h: usize, value: Value, heap: &mut Heap) -> NativeStep {
    let callback = slot(heap, h, "__ih_fn");
    let count = slot_int(heap, h, "__ih_count");
    let iterator = slot(heap, h, "__ih_iter");
    NativeStep::Try {
        callee: callback,
        this_arg: Value::Undefined,
        args: vec![value, Value::Int(count)],
        then: Box::new(move |mapped, heap| {
            heap.set_prop(h, "__ih_count", Value::Int(count + 1));
            NativeStep::Done(iter_result(heap, mapped, false))
        }),
        catch: Box::new(move |thrown, heap| close_and_throw(h, iterator, thrown, heap)),
    }
}

fn filter_value(h: usize, value: Value, heap: &mut Heap) -> NativeStep {
    let callback = slot(heap, h, "__ih_fn");
    let count = slot_int(heap, h, "__ih_count");
    let iterator = slot(heap, h, "__ih_iter");
    NativeStep::Try {
        callee: callback,
        this_arg: Value::Undefined,
        args: vec![value.clone(), Value::Int(count)],
        then: Box::new(move |selected, heap| {
            heap.set_prop(h, "__ih_count", Value::Int(count + 1));
            if is_truthy(&selected) {
                NativeStep::Done(iter_result(heap, value, false))
            } else {
                step(h, heap)
            }
        }),
        catch: Box::new(move |thrown, heap| close_and_throw(h, iterator, thrown, heap)),
    }
}

fn take_step(h: usize, heap: &mut Heap) -> NativeStep {
    let remaining = slot_number(heap, h, "__ih_remaining");
    if remaining <= 0.0 {
        complete(h, heap);
        let iterator = slot(heap, h, "__ih_iter");
        return close_then(iterator, Box::new(|heap: &mut Heap| NativeStep::Done(iter_result(heap, Value::Undefined, true))), heap);
    }
    if remaining.is_finite() {
        heap.set_prop(h, "__ih_remaining", Value::Number(remaining - 1.0));
    }
    pull(h, heap, Box::new(move |value, heap| NativeStep::Done(iter_result(heap, value, false))))
}

fn drop_step(h: usize, heap: &mut Heap) -> NativeStep {
    let remaining = slot_number(heap, h, "__ih_remaining");
    if remaining > 0.0 {
        if remaining.is_finite() {
            heap.set_prop(h, "__ih_remaining", Value::Number(remaining - 1.0));
        }
        return pull(h, heap, Box::new(move |_, heap| drop_step(h, heap)));
    }
    pull(h, heap, Box::new(move |value, heap| NativeStep::Done(iter_result(heap, value, false))))
}

fn flat_map_step(h: usize, heap: &mut Heap) -> NativeStep {
    let inner = slot(heap, h, "__ih_inner");
    if !matches!(inner, Value::Undefined) {
        let inner_next = slot(heap, h, "__ih_inner_next");
        return NativeStep::Call {
            callee: inner_next,
            this_arg: inner,
            args: Vec::new(),
            then: Box::new(move |result, heap| {
                let Value::Object(result_id) = result else {
                    complete(h, heap);
                    return throw_type_error(heap, "iterator result is not an object");
                };
                if is_truthy(&heap.get_prop(result_id, "done")) {
                    heap.set_prop(h, "__ih_inner", Value::Undefined);
                    return flat_map_step(h, heap);
                }
                let value = heap.get_prop(result_id, "value");
                NativeStep::Done(iter_result(heap, value, false))
            }),
        };
    }
    pull(h, heap, Box::new(move |value, heap| flat_map_value(h, value, heap)))
}

fn flat_map_value(h: usize, value: Value, heap: &mut Heap) -> NativeStep {
    let callback = slot(heap, h, "__ih_fn");
    let count = slot_int(heap, h, "__ih_count");
    let outer = slot(heap, h, "__ih_iter");
    let outer_for_catch = outer.clone();
    NativeStep::Try {
        callee: callback,
        this_arg: Value::Undefined,
        args: vec![value, Value::Int(count)],
        then: Box::new(move |mapped, heap| {
            heap.set_prop(h, "__ih_count", Value::Int(count + 1));
            flattenable(h, outer, mapped, heap)
        }),
        catch: Box::new(move |thrown, heap| close_and_throw(h, outer_for_catch, thrown, heap)),
    }
}

/// GetIteratorFlattenable for `flatMap`: the mapped value must be an object,
/// and its `Symbol.iterator` (when it has one) supplies the inner iterator.
fn flattenable(h: usize, outer: Value, mapped: Value, heap: &mut Heap) -> NativeStep {
    if !is_object(&mapped) {
        return close_and_throw(h, outer, type_error_value(heap, "flatMap mapper must return an object"), heap);
    }
    let method = resolve_get_prop(&mapped, "Symbol.iterator", None, heap);
    if matches!(method, Value::Undefined | Value::Null) {
        let next = resolve_get_prop(&mapped, "next", None, heap);
        return adopt_inner(h, mapped, next, heap);
    }
    NativeStep::Call {
        callee: method,
        this_arg: mapped,
        args: Vec::new(),
        then: Box::new(move |iterator, heap| {
            if !is_object(&iterator) {
                return close_and_throw(h, outer, type_error_value(heap, "flatMap inner iterator is not an object"), heap);
            }
            let next = resolve_get_prop(&iterator, "next", None, heap);
            adopt_inner(h, iterator, next, heap)
        }),
    }
}

fn adopt_inner(h: usize, iterator: Value, next: Value, heap: &mut Heap) -> NativeStep {
    heap.set_prop(h, "__ih_inner", iterator);
    heap.set_prop(h, "__ih_inner_next", next);
    flat_map_step(h, heap)
}

/// Drives the receiver's iterator for a consuming method: `body` sees each
/// value with its index and the continuation for the next one, and `finish`
/// makes the result once the iterator is done.
fn consume(iterator: Value, next: Value, counter: usize, body: Body, finish: Finish) -> NativeStep {
    NativeStep::Call {
        callee: next.clone(),
        this_arg: iterator.clone(),
        args: Vec::new(),
        then: Box::new(move |result, heap| {
            let Value::Object(result_id) = result else {
                return throw_type_error(heap, "iterator result is not an object");
            };
            let result = Value::Object(result_id);
            let rethrow: native_call::AbruptFn = Rc::new(|_, thrown| NativeStep::Throw(thrown));
            let value_rethrow = rethrow.clone();
            native_call::get_step(
                result.clone(),
                "done",
                heap,
                Box::new(move |done, heap| {
                    if is_truthy(&done) {
                        return finish(heap);
                    }
                    native_call::get_step(
                        result,
                        "value",
                        heap,
                        Box::new(move |value, heap| {
                            let (next_iterator, next_next) = (iterator.clone(), next.clone());
                            let (next_body, next_finish) = (body.clone(), finish.clone());
                            let cont: Cont = Box::new(move |_: &mut Heap| {
                                consume(next_iterator, next_next, counter + 1, next_body, next_finish)
                            });
                            body(value, counter, iterator, cont, heap)
                        }),
                        value_rethrow,
                    )
                }),
                rethrow,
            )
        }),
    }
}

/// Validates the receiver and callback, then runs the consuming loop.
fn consumer(args: &[Value], ctx: &mut BuiltinContext, method: &str, callback: bool, body: Body, finish: Finish) -> Result<Value, BuiltinError> {
    let this = receiver_object(args, ctx.heap, method)?;
    if callback {
        let function = args.get(1).cloned().unwrap_or(Value::Undefined);
        if !is_callable_value(&function, ctx.heap) {
            let step = close_then(
                this,
                Box::new(move |heap: &mut Heap| throw_type_error(heap, "Iterator helper callback is not a function")),
                ctx.heap,
            );
            return run(step, ctx.heap);
        }
    }
    let (iterator, next) = direct(&this, ctx.heap);
    run(consume(iterator, next, 0, body, finish), ctx.heap)
}

pub fn reduce(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let callback = args.get(1).cloned().unwrap_or(Value::Undefined);
    let accumulator: Rc<RefCell<Option<Value>>> = Rc::new(RefCell::new(args.get(2).cloned().filter(|_| args.len() >= 3)));
    let acc_body = accumulator.clone();
    let body: Body = Rc::new(move |value, index, iterator, cont, heap| {
        let current = acc_body.borrow_mut().take();
        match current {
            None => {
                *acc_body.borrow_mut() = Some(value);
                cont(heap)
            }
            Some(previous) => {
                let store = acc_body.clone();
                let catch_iterator = iterator.clone();
                NativeStep::Try {
                    callee: callback.clone(),
                    this_arg: Value::Undefined,
                    args: vec![previous, value, Value::Int(index as i32)],
                    then: Box::new(move |result, heap| {
                        *store.borrow_mut() = Some(result);
                        cont(heap)
                    }),
                    catch: Box::new(move |thrown, heap| {
                        close_then(catch_iterator, Box::new(move |_: &mut Heap| NativeStep::Throw(thrown)), heap)
                    }),
                }
            }
        }
    });
    let finish_acc = accumulator.clone();
    let finish: Finish = Rc::new(move |heap| match finish_acc.borrow_mut().take() {
        Some(result) => NativeStep::Done(result),
        None => throw_type_error(heap, "Reduce of empty iterator with no initial value"),
    });
    consumer(args, ctx, "reduce", true, body, finish)
}

pub fn to_array(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let items: Rc<RefCell<Vec<Value>>> = Rc::new(RefCell::new(Vec::new()));
    let push = items.clone();
    let body: Body = Rc::new(move |value, _, _, cont, heap| {
        push.borrow_mut().push(value);
        cont(heap)
    });
    let finish: Finish = Rc::new(move |heap| {
        let id = heap.alloc_array();
        let values = std::mem::take(&mut *items.borrow_mut());
        heap.array_splice(id, values);
        NativeStep::Done(Value::Array(id))
    });
    consumer(args, ctx, "toArray", false, body, finish)
}

pub fn for_each(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let callback = args.get(1).cloned().unwrap_or(Value::Undefined);
    let body: Body = Rc::new(move |value, index, iterator, cont, heap| {
        let catch_iterator = iterator.clone();
        NativeStep::Try {
            callee: callback.clone(),
            this_arg: Value::Undefined,
            args: vec![value, Value::Int(index as i32)],
            then: Box::new(move |_, heap| cont(heap)),
            catch: Box::new(move |thrown, heap| {
                close_then(catch_iterator, Box::new(move |_: &mut Heap| NativeStep::Throw(thrown)), heap)
            }),
        }
    });
    let finish: Finish = Rc::new(|_| NativeStep::Done(Value::Undefined));
    consumer(args, ctx, "forEach", true, body, finish)
}

/// Shared shape of `some`, `every` and `find`: `stop_when` is the predicate
/// result that ends the loop, `on_stop` the value it ends with (given the
/// element), and `on_end` the value when the iterator runs out.
fn search(args: &[Value], ctx: &mut BuiltinContext, method: &str, stop_when: bool, on_stop: fn(Value) -> Value, on_end: Value) -> Result<Value, BuiltinError> {
    let callback = args.get(1).cloned().unwrap_or(Value::Undefined);
    let body: Body = Rc::new(move |value, index, iterator, cont, heap| {
        let catch_iterator = iterator.clone();
        let element = value.clone();
        NativeStep::Try {
            callee: callback.clone(),
            this_arg: Value::Undefined,
            args: vec![value, Value::Int(index as i32)],
            then: Box::new(move |result, heap| {
                if is_truthy(&result) == stop_when {
                    let answer = on_stop(element);
                    close_then(iterator, Box::new(move |_: &mut Heap| NativeStep::Done(answer)), heap)
                } else {
                    cont(heap)
                }
            }),
            catch: Box::new(move |thrown, heap| {
                close_then(catch_iterator, Box::new(move |_: &mut Heap| NativeStep::Throw(thrown)), heap)
            }),
        }
    });
    let end = on_end.clone();
    let finish: Finish = Rc::new(move |_| NativeStep::Done(end.clone()));
    consumer(args, ctx, method, true, body, finish)
}

pub fn some(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    search(args, ctx, "some", true, |_| Value::Bool(true), Value::Bool(false))
}

pub fn every(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    search(args, ctx, "every", false, |_| Value::Bool(false), Value::Bool(true))
}

pub fn find(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    search(args, ctx, "find", true, |element| element, Value::Undefined)
}
