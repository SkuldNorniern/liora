//! `Promise`: construction, resolving functions, `then`/`catch`/`finally`,
//! the statics and combinators, and the job runner the VM calls at each
//! microtask checkpoint. Promise state and reactions live in the heap
//! (`heap::execution`); handlers run as jobs, never synchronously.
//!
//! Builtins that close over values (resolving functions, combinator element
//! functions) are bound builtins whose bound value packs what they need.
use crate::runtime::JsStr;

use std::rc::Rc;

use super::native_call::{self, NativeStep};
use super::{BuiltinContext, BuiltinError, error, is_callable_value};
use crate::runtime::{Heap, Job, PromiseState, Reaction, ReactionKind, Value};

fn b(name: &str) -> u16 {
    super::resolve("Promise", name).expect("promise builtins are registered")
}

fn type_error(heap: &mut Heap, message: &str) -> BuiltinError {
    BuiltinError::Throw(error::type_error(&[Value::String(JsStr::from(message.to_string()))], heap))
}

/// The promise id a method was called on: a promise value, or the id a
/// bound promise method carries.
fn this_promise(value: Option<&Value>) -> Option<usize> {
    match value {
        Some(Value::Promise(id)) => Some(*id),
        Some(Value::Int(id)) if *id >= 0 => Some(*id as usize),
        _ => None,
    }
}

fn pack(heap: &mut Heap, values: Vec<Value>) -> Value {
    let id = heap.alloc_array();
    heap.array_splice(id, values);
    Value::Array(id)
}

fn unpack(heap: &Heap, value: Option<&Value>) -> Vec<Value> {
    match value {
        Some(Value::Array(id)) => heap.array_elements(*id).map(<[Value]>::to_vec).unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// A resolve/reject pair for `promise` that works once between them.
fn resolving_functions(heap: &mut Heap, promise: usize) -> (Value, Value) {
    let token = heap.alloc_bare_object();
    let bound = pack(heap, vec![Value::Int(promise as i32), Value::Object(token)]);
    (
        Value::BoundBuiltin(b("resolve_fn"), Box::new(bound.clone()), false),
        Value::BoundBuiltin(b("reject_fn"), Box::new(bound), false),
    )
}

/// Spends a resolving pair's token; false when it was already used.
fn spend(heap: &mut Heap, packed: &[Value]) -> Option<usize> {
    let (Some(Value::Int(promise)), Some(Value::Object(token))) = (packed.first(), packed.get(1)) else { return None };
    if heap.object_has_own_property(*token, "done") {
        return None;
    }
    heap.set_prop(*token, "done", Value::Bool(true));
    Some(*promise as usize)
}

/// A resolve function: adopts thenables, fulfills with anything else.
pub fn resolve_fn(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let packed = unpack(ctx.heap, args.first());
    if let Some(promise) = spend(ctx.heap, &packed) {
        adopt(ctx.heap, promise, args.get(1).cloned().unwrap_or(Value::Undefined));
    }
    Ok(Value::Undefined)
}

/// A reject function.
pub fn reject_fn(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let packed = unpack(ctx.heap, args.first());
    if let Some(promise) = spend(ctx.heap, &packed) {
        ctx.heap.settle(promise, PromiseState::Rejected(args.get(1).cloned().unwrap_or(Value::Undefined)));
    }
    Ok(Value::Undefined)
}

/// Resolves without the promise's own once-only flag (the caller's
/// resolving functions guard that).
fn adopt(heap: &mut Heap, promise: usize, value: Value) {
    if let Some(record) = heap.get_promise_mut(promise) {
        record.resolved = false;
    }
    heap.resolve_promise(promise, value);
}

/// `new Promise(executor)`.
pub fn promise_constructor(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let executor = args.first().cloned().unwrap_or(Value::Undefined);
    if !is_callable_value(&executor, ctx.heap) {
        return Err(type_error(ctx.heap, "Promise resolver is not a function"));
    }
    let promise = ctx.heap.alloc_promise(PromiseState::Pending);
    let (resolve, reject) = resolving_functions(ctx.heap, promise);
    let step = NativeStep::Try {
        callee: executor,
        this_arg: Value::Undefined,
        args: vec![resolve, reject.clone()],
        then: Box::new(move |_, _| NativeStep::Done(Value::Promise(promise))),
        catch: Box::new(move |thrown, heap| {
            let packed = match &reject {
                Value::BoundBuiltin(_, bound, _) => unpack(heap, Some(bound)),
                _ => Vec::new(),
            };
            if let Some(promise) = spend(heap, &packed) {
                heap.settle(promise, PromiseState::Rejected(thrown));
            }
            NativeStep::Done(Value::Promise(promise))
        }),
    };
    native_call::run(step, ctx.heap)
}

fn reaction(kind: ReactionKind, handler: Value, capability: Option<usize>, heap: &Heap) -> Reaction {
    let handler = if is_callable_value(&handler, heap) { handler } else { Value::Undefined };
    Reaction { kind, handler, capability, resume: None }
}

/// `then(onFulfilled, onRejected)` on promise `id`: a new derived promise.
fn then_on(heap: &mut Heap, id: usize, on_fulfilled: Value, on_rejected: Value) -> Value {
    let derived = heap.alloc_promise(PromiseState::Pending);
    let derived_value = Value::Promise(derived);
    let fulfilled = reaction(ReactionKind::Fulfill, on_fulfilled, Some(derived), heap);
    let rejected = reaction(ReactionKind::Reject, on_rejected, Some(derived), heap);
    heap.subscribe(id, fulfilled, rejected);
    derived_value
}

/// Whether the value is a promise, for `realm/generic.js`.
pub fn is_promise(args: &[Value], _heap: &mut Heap) -> Value {
    Value::Bool(matches!(args.first(), Some(Value::Promise(_))))
}

pub fn promise_then(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let Some(id) = this_promise(args.first()) else {
        return Err(type_error(ctx.heap, "Promise.prototype.then called on incompatible receiver"));
    };
    let (on_fulfilled, on_rejected) = (args.get(1).cloned().unwrap_or(Value::Undefined), args.get(2).cloned().unwrap_or(Value::Undefined));
    Ok(then_on(ctx.heap, id, on_fulfilled, on_rejected))
}

pub fn promise_catch(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let Some(id) = this_promise(args.first()) else {
        return Err(type_error(ctx.heap, "Promise.prototype.catch called on incompatible receiver"));
    };
    Ok(then_on(ctx.heap, id, Value::Undefined, args.get(1).cloned().unwrap_or(Value::Undefined)))
}

/// `finally(onFinally)`: runs `onFinally` either way, then passes the
/// original outcome on (or `onFinally`'s own rejection).
pub fn promise_finally(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let Some(id) = this_promise(args.first()) else {
        return Err(type_error(ctx.heap, "Promise.prototype.finally called on incompatible receiver"));
    };
    let on_finally = args.get(1).cloned().unwrap_or(Value::Undefined);
    if !is_callable_value(&on_finally, ctx.heap) {
        return Ok(then_on(ctx.heap, id, on_finally.clone(), on_finally));
    }
    let fulfilled = pack(ctx.heap, vec![on_finally.clone(), Value::Bool(false)]);
    let rejected = pack(ctx.heap, vec![on_finally, Value::Bool(true)]);
    let then_finally = Value::BoundBuiltin(b("finallyStep"), Box::new(fulfilled), false);
    let catch_finally = Value::BoundBuiltin(b("finallyStep"), Box::new(rejected), false);
    Ok(then_on(ctx.heap, id, then_finally, catch_finally))
}

/// One side of `finally`: call `onFinally()`, wait for its result, then
/// return the value or rethrow the reason.
pub fn finally_step(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let packed = unpack(ctx.heap, args.first());
    let on_finally = packed.first().cloned().unwrap_or(Value::Undefined);
    let rethrow = matches!(packed.get(1), Some(Value::Bool(true)));
    let outcome = args.get(1).cloned().unwrap_or(Value::Undefined);
    let step = NativeStep::Call {
        callee: on_finally,
        this_arg: Value::Undefined,
        args: Vec::new(),
        then: Box::new(move |result, heap| {
            let waited = heap.promise_resolve(result);
            let pass = pack(heap, vec![outcome, Value::Bool(rethrow)]);
            let pass_on = Value::BoundBuiltin(b("passOutcome"), Box::new(pass), false);
            NativeStep::Done(then_on(heap, waited, pass_on, Value::Undefined))
        }),
    };
    native_call::run(step, ctx.heap)
}

/// Returns (or throws) the outcome a `finally` passes on.
pub fn pass_outcome(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let packed = unpack(ctx.heap, args.first());
    let outcome = packed.first().cloned().unwrap_or(Value::Undefined);
    if matches!(packed.get(1), Some(Value::Bool(true))) {
        return Err(BuiltinError::Throw(outcome));
    }
    Ok(outcome)
}

/// `Promise.resolve(value)`.
pub fn promise_resolve_static(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    Ok(Value::Promise(ctx.heap.promise_resolve(value)))
}

/// `Promise.reject(reason)`.
pub fn promise_reject_static(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let reason = args.first().cloned().unwrap_or(Value::Undefined);
    Ok(Value::Promise(ctx.heap.alloc_promise(PromiseState::Rejected(reason))))
}

/// `Promise.withResolvers()`.
pub fn with_resolvers(_args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let promise = ctx.heap.alloc_promise(PromiseState::Pending);
    let (resolve, reject) = resolving_functions(ctx.heap, promise);
    let object = ctx.heap.alloc_object();
    ctx.heap.set_prop(object, "promise", Value::Promise(promise));
    ctx.heap.set_prop(object, "resolve", resolve);
    ctx.heap.set_prop(object, "reject", reject);
    Ok(Value::Object(object))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Combinator {
    All,
    AllSettled,
    Race,
    Any,
}

/// Shared state of one combinator call: its result promise, the values
/// collected so far, and how many inputs are still pending.
fn aggregate(heap: &mut Heap, result: usize) -> usize {
    let state = heap.alloc_bare_object();
    let values = heap.alloc_array();
    heap.set_prop(state, "result", Value::Int(result as i32));
    heap.set_prop(state, "values", Value::Array(values));
    // One extra count for the iteration itself, released when it ends.
    heap.set_prop(state, "remaining", Value::Int(1));
    state
}

fn adjust_remaining(heap: &mut Heap, state: usize, delta: i32) -> i32 {
    let left = match heap.get_prop(state, "remaining") {
        Value::Int(n) => n + delta,
        _ => delta,
    };
    heap.set_prop(state, "remaining", Value::Int(left));
    left
}

/// When nothing is left pending, settle the combinator's result.
fn finish_aggregate(heap: &mut Heap, state: usize, kind: Combinator) {
    if adjust_remaining(heap, state, -1) != 0 {
        return;
    }
    let Value::Int(result) = heap.get_prop(state, "result") else { return };
    let values = heap.get_prop(state, "values");
    match kind {
        Combinator::Any => {
            let error = error::aggregate_error_value(heap, values, "All promises were rejected");
            heap.reject_promise(result as usize, error);
        }
        _ => heap.resolve_promise(result as usize, values),
    }
}

fn combinator(args: &[Value], ctx: &mut BuiltinContext, kind: Combinator) -> Result<Value, BuiltinError> {
    let result = ctx.heap.alloc_promise(PromiseState::Pending);
    let state = aggregate(ctx.heap, result);
    let index = Rc::new(std::cell::Cell::new(0usize));
    let counter = index.clone();
    // An error from the iteration itself rejects the result instead of escaping.
    let abrupt: native_call::AbruptFn = Rc::new(move |heap, thrown| {
        heap.reject_promise(result, thrown);
        NativeStep::Done(Value::Promise(result))
    });
    let step = native_call::for_each_value_with(
        args.first().cloned().unwrap_or(Value::Undefined),
        ctx.heap,
        Rc::new(move |heap, item| {
            let position = counter.get();
            counter.set(position + 1);
            let promise = heap.promise_resolve(item);
            if let Value::Array(values) = heap.get_prop(state, "values") {
                heap.set_array_prop(values, &position.to_string(), Value::Undefined);
            }
            let element = |heap: &mut Heap, name: &str| {
                let bound = pack(heap, vec![Value::Object(state), Value::Int(position as i32)]);
                Value::BoundBuiltin(b(name), Box::new(bound), false)
            };
            let (resolve, reject) = resolving_functions(heap, result);
            let (on_fulfilled, on_rejected) = match kind {
                Combinator::All => (element(heap, "allResolveElement"), reject),
                Combinator::AllSettled => (element(heap, "allSettledFulfilled"), element(heap, "allSettledRejected")),
                Combinator::Race => (resolve, reject),
                Combinator::Any => (resolve, element(heap, "anyRejectElement")),
            };
            if kind != Combinator::Race {
                adjust_remaining(heap, state, 1);
            }
            let fulfilled = reaction(ReactionKind::Fulfill, on_fulfilled, None, heap);
            let rejected = reaction(ReactionKind::Reject, on_rejected, None, heap);
            heap.subscribe(promise, fulfilled, rejected);
            Ok(())
        }),
        Rc::new(move |heap| {
            if kind != Combinator::Race {
                finish_aggregate(heap, state, kind);
            }
            Value::Promise(result)
        }),
        abrupt,
    );
    match step {
        NativeStep::Throw(thrown) => {
            ctx.heap.reject_promise(result, thrown);
            Ok(Value::Promise(result))
        }
        step => native_call::run(step, ctx.heap),
    }
}

pub fn promise_all(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    combinator(args, ctx, Combinator::All)
}
pub fn promise_all_settled(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    combinator(args, ctx, Combinator::AllSettled)
}
pub fn promise_race(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    combinator(args, ctx, Combinator::Race)
}
pub fn promise_any(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    combinator(args, ctx, Combinator::Any)
}

/// Records one combinator element (once) and finishes when all are in.
fn element(args: &[Value], ctx: &mut BuiltinContext, kind: Combinator, value: Value) -> Result<Value, BuiltinError> {
    let packed = unpack(ctx.heap, args.first());
    let (Some(Value::Object(state)), Some(Value::Int(index))) = (packed.first(), packed.get(1)) else {
        return Ok(Value::Undefined);
    };
    let (state, index) = (*state, *index as usize);
    let key = format!("called{index}");
    if ctx.heap.object_has_own_property(state, &key) {
        return Ok(Value::Undefined);
    }
    ctx.heap.set_prop(state, &key, Value::Bool(true));
    if let Value::Array(values) = ctx.heap.get_prop(state, "values") {
        ctx.heap.set_array_prop(values, &index.to_string(), value);
    }
    finish_aggregate(ctx.heap, state, kind);
    Ok(Value::Undefined)
}

pub fn all_resolve_element(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let value = args.get(1).cloned().unwrap_or(Value::Undefined);
    element(args, ctx, Combinator::All, value)
}

fn settled_record(heap: &mut Heap, status: &str, key: &str, value: Value) -> Value {
    let record = heap.alloc_object();
    heap.set_prop(record, "status", Value::String(JsStr::from(status.to_string())));
    heap.set_prop(record, key, value);
    Value::Object(record)
}

pub fn all_settled_fulfilled(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let value = args.get(1).cloned().unwrap_or(Value::Undefined);
    let record = settled_record(ctx.heap, "fulfilled", "value", value);
    element(args, ctx, Combinator::AllSettled, record)
}

pub fn all_settled_rejected(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let reason = args.get(1).cloned().unwrap_or(Value::Undefined);
    let record = settled_record(ctx.heap, "rejected", "reason", reason);
    element(args, ctx, Combinator::AllSettled, record)
}

pub fn any_reject_element(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let reason = args.get(1).cloned().unwrap_or(Value::Undefined);
    element(args, ctx, Combinator::Any, reason)
}

/// Runs every queued promise job, including the ones they queue, then
/// finishes with `done`.
pub fn run_jobs(heap: &mut Heap, done: Value) -> NativeStep {
    let Some(job) = heap.next_job() else {
        return NativeStep::Done(done);
    };
    match job {
        Job::Reaction { reaction, argument } => {
            if let Some(generator) = reaction.resume {
                // An `await` resumes its async function: with the value, or by throwing.
                let name = if reaction.kind == ReactionKind::Fulfill { "asyncResume" } else { "asyncThrow" };
                return NativeStep::Call {
                    callee: Value::BoundBuiltin(b(name), Box::new(Value::Generator(generator)), false),
                    this_arg: Value::Undefined,
                    args: vec![argument],
                    then: Box::new(move |_, heap| run_jobs(heap, done)),
                };
            }
            let capability = reaction.capability;
            if matches!(reaction.handler, Value::Undefined) {
                // No handler: the outcome passes through to the derived promise.
                if let Some(capability) = capability {
                    match reaction.kind {
                        ReactionKind::Fulfill => heap.resolve_promise(capability, argument),
                        ReactionKind::Reject => heap.reject_promise(capability, argument),
                    }
                }
                return run_jobs(heap, done);
            }
            let after = done.clone();
            NativeStep::Try {
                callee: reaction.handler,
                this_arg: Value::Undefined,
                args: vec![argument],
                then: Box::new(move |value, heap| {
                    if let Some(capability) = capability {
                        heap.resolve_promise(capability, value);
                    }
                    run_jobs(heap, done)
                }),
                catch: Box::new(move |thrown, heap| {
                    if let Some(capability) = capability {
                        heap.reject_promise(capability, thrown);
                    }
                    run_jobs(heap, after)
                }),
            }
        }
        Job::Callback { callback } => {
            let after = done.clone();
            NativeStep::Try {
                callee: callback,
                this_arg: Value::Undefined,
                args: Vec::new(),
                then: Box::new(move |_, heap| run_jobs(heap, done)),
                catch: Box::new(move |thrown, heap| {
                    // A throwing microtask is reported; the others still run.
                    let message = format!("Uncaught {}", heap.format_thrown_value(&thrown));
                    if !crate::host::print_via_host(&[&message]) {
                        eprintln!("{message}");
                    }
                    run_jobs(heap, after)
                }),
            }
        }
        Job::ResolveThenable { promise, thenable, then } => {
            let (resolve, reject) = resolving_functions(heap, promise);
            if let Value::Promise(source) = thenable {
                // A native promise is followed directly.
                let fulfilled = reaction(ReactionKind::Fulfill, resolve, None, heap);
                let rejected = reaction(ReactionKind::Reject, reject, None, heap);
                heap.subscribe(source, fulfilled, rejected);
                return run_jobs(heap, done);
            }
            let after = done.clone();
            let reject_on_throw = reject.clone();
            NativeStep::Try {
                callee: then,
                this_arg: thenable,
                args: vec![resolve, reject],
                then: Box::new(move |_, heap| run_jobs(heap, done)),
                catch: Box::new(move |thrown, heap| {
                    let packed = match &reject_on_throw {
                        Value::BoundBuiltin(_, bound, _) => unpack(heap, Some(bound)),
                        _ => Vec::new(),
                    };
                    if let Some(promise) = spend(heap, &packed) {
                        heap.settle(promise, PromiseState::Rejected(thrown));
                    }
                    run_jobs(heap, after)
                }),
            }
        }
    }
}

fn awaiting(args: &[Value], throwing: bool) -> Result<Value, BuiltinError> {
    match args.first() {
        Some(Value::Generator(gen_id)) => Err(BuiltinError::ResumeGenerator {
            gen_id: *gen_id,
            sent_value: args.get(1).cloned().unwrap_or(Value::Undefined),
            throwing,
        }),
        _ => Ok(Value::Undefined),
    }
}

/// An awaited promise fulfilled: the async function continues with the value.
pub fn async_resume(args: &[Value], _ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    awaiting(args, false)
}

/// An awaited promise rejected: the reason is thrown where the async function awaited.
pub fn async_throw(args: &[Value], _ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    awaiting(args, true)
}
