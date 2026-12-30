use super::native_call::{self, NativeStep};
use super::{BuiltinContext, BuiltinError};
use crate::runtime::{JsStr, AsyncGenKind, AsyncGenRequest, GeneratorStatus, Heap, PromiseState, Value};

/// The generator that `next`, `return` or `throw` was called on.
fn generator_of(args: &[Value], heap: &mut Heap) -> Result<usize, BuiltinError> {
    match args.first() {
        Some(&Value::Generator(id)) if heap.get_generator(id).is_some_and(|state| state.async_requests.is_none()) => Ok(id),
        _ => Err(BuiltinError::Throw(not_a_generator("a generator", heap))),
    }
}

fn not_a_generator(wanted: &str, heap: &mut Heap) -> Value {
    super::error::type_error(&[Value::String(format!("The receiver is not {wanted}").into())], heap)
}

fn argument(args: &[Value]) -> Value {
    args.get(1).cloned().unwrap_or(Value::Undefined)
}

pub fn next(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let gen_id = generator_of(args, ctx.heap)?;
    Err(BuiltinError::ResumeGenerator { gen_id, sent_value: argument(args), throwing: false })
}

pub fn generator_return(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let gen_id = generator_of(args, ctx.heap)?;
    let return_value = argument(args);
    if let Some(gs) = ctx.heap.get_generator_mut(gen_id) {
        if matches!(gs.status, GeneratorStatus::Suspended | GeneratorStatus::Running) {
            // The `yield` it is paused at returns, running any `finally` first.
            gs.return_pending = true;
            return Err(BuiltinError::ResumeGenerator { gen_id, sent_value: return_value, throwing: false });
        }
        gs.status = GeneratorStatus::Completed;
    }
    Ok(iter_result(ctx.heap, return_value, true))
}

pub fn generator_throw(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let gen_id = generator_of(args, ctx.heap)?;
    Err(BuiltinError::ResumeGenerator { gen_id, sent_value: argument(args), throwing: true })
}

pub fn async_next(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    async_call(args, AsyncGenKind::Next, ctx)
}

pub fn async_return(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    async_call(args, AsyncGenKind::Return, ctx)
}

pub fn async_throw(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    async_call(args, AsyncGenKind::Throw, ctx)
}

fn async_call(args: &[Value], kind: AsyncGenKind, ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let step = match args.first() {
        Some(&Value::Generator(id)) => async_request(id, kind, argument(args), ctx.heap),
        _ => None,
    };
    match step {
        Some(step) => native_call::run(step, ctx.heap),
        None => {
            let promise = ctx.heap.alloc_promise(PromiseState::Pending);
            let thrown = not_a_generator("an async generator", ctx.heap);
            ctx.heap.reject_promise(promise, thrown);
            Ok(Value::Promise(promise))
        }
    }
}

/// `{ value, done }`.
pub fn iter_result(heap: &mut Heap, value: Value, done: bool) -> Value {
    let id = heap.alloc_object();
    heap.set_prop(id, "value", value);
    heap.set_prop(id, "done", Value::Bool(done));
    Value::Object(id)
}

/// A `next`/`throw`/`return` call on an async generator: it queues the
/// request and answers its promise; the generator runs the request now
/// unless it is already busy with an earlier one. `None` for other generators.
fn async_request(gen_id: usize, kind: AsyncGenKind, value: Value, heap: &mut Heap) -> Option<NativeStep> {
    heap.get_generator(gen_id)?.async_requests.as_ref()?;
    let promise = heap.alloc_promise(PromiseState::Pending);
    let gs = heap.get_generator_mut(gen_id)?;
    let requests = gs.async_requests.as_mut()?;
    requests.push_back(AsyncGenRequest { kind, value, promise });
    if gs.busy {
        return Some(NativeStep::Done(Value::Promise(promise)));
    }
    Some(drain(gen_id, heap, Value::Promise(promise)))
}

/// Runs an async generator's waiting requests: settles those it can answer
/// at once (it has finished), and resumes it for the first that needs it.
/// The step finishes with `result`.
pub fn drain(gen_id: usize, heap: &mut Heap, result: Value) -> NativeStep {
    loop {
        let Some(gs) = heap.get_generator_mut(gen_id) else {
            return NativeStep::Done(result);
        };
        if gs.busy {
            return NativeStep::Done(result);
        }
        let Some(front) = gs.async_requests.as_ref().and_then(|q| q.front().cloned()) else {
            return NativeStep::Done(result);
        };
        let finished = match gs.status {
            GeneratorStatus::Completed => true,
            // Returning or throwing before the body starts finishes it.
            GeneratorStatus::NotStarted if front.kind != AsyncGenKind::Next => {
                gs.status = GeneratorStatus::Completed;
                true
            }
            _ => false,
        };
        if finished {
            if let Some(q) = gs.async_requests.as_mut() {
                q.pop_front();
            }
            match front.kind {
                AsyncGenKind::Throw => heap.reject_promise(front.promise, front.value),
                AsyncGenKind::Return => {
                    let done = iter_result(heap, front.value, true);
                    heap.resolve_promise(front.promise, done);
                }
                AsyncGenKind::Next => {
                    let done = iter_result(heap, Value::Undefined, true);
                    heap.resolve_promise(front.promise, done);
                }
            }
            continue;
        }
        gs.busy = true;
        gs.return_pending = front.kind == AsyncGenKind::Return;
        let name = if front.kind == AsyncGenKind::Throw { "asyncThrow" } else { "asyncResume" };
        let resume = super::resolve("Promise", name).expect("async resume builtins are registered");
        return NativeStep::call_with(
            Value::BoundBuiltin(false, resume, Box::new(Value::Generator(gen_id))),
            Value::Undefined,
            vec![front.value],
            vec![result],
            |state, _, _| NativeStep::Done(state.into_iter().next().unwrap_or(Value::Undefined)),
        );
    }
}

/// The async generator produced `outcome` for its current request (a
/// `yield` when `done` is false, else its completion or throw).
pub fn settle_request(gen_id: usize, heap: &mut Heap, outcome: Result<Value, Value>, done: bool) {
    let Some(gs) = heap.get_generator_mut(gen_id) else { return };
    gs.busy = false;
    if done {
        gs.status = GeneratorStatus::Completed;
    }
    let front = gs.async_requests.as_mut().and_then(|q| q.pop_front());
    let more = gs.async_requests.as_ref().is_some_and(|q| !q.is_empty());
    if let Some(front) = front {
        match outcome {
            Ok(value) => {
                let result = iter_result(heap, value, done);
                heap.resolve_promise(front.promise, result);
            }
            Err(thrown) => heap.reject_promise(front.promise, thrown),
        }
    }
    if more {
        let drain = super::resolve("Promise", "asyncGenDrain").expect("asyncGenDrain is registered");
        heap.enqueue_microtask(Value::BoundBuiltin(false, drain, Box::new(Value::Generator(gen_id))));
    }
}

/// A queued continuation of an async generator's requests.
pub fn async_gen_drain(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    match args.first() {
        Some(Value::Generator(id)) => {
            let step = drain(*id, ctx.heap, Value::Undefined);
            native_call::run(step, ctx.heap)
        }
        _ => Ok(Value::Undefined),
    }
}

/// Whether a loop can run the generator itself instead of calling its `next`.
pub(crate) fn steps(id: usize, heap: &Heap) -> bool {
    thread_local! {
        static NEXT: (JsStr, Option<u32>) = (crate::runtime::heap::shapes::name("next"), super::resolve("Generator", "next"));
    }
    let ready = heap.get_generator(id).is_some_and(|state| {
        matches!(state.status, GeneratorStatus::NotStarted | GeneratorStatus::Suspended)
            && state.async_requests.is_none()
            && state.held.is_none()
            && !state.starting
    });
    ready
        && NEXT.with(|(name, next)| {
            heap.plain_home(&Value::Generator(id)).is_some_and(|home| matches!(heap.quick_method(&Value::Object(home), name), Some(Value::Builtin(found)) if Some(found) == *next))
        })
}
