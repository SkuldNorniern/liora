use crate::runtime::JsStr;
use super::native_call::{self, NativeStep};
use super::{BuiltinContext, BuiltinError};
use crate::runtime::{AsyncGenKind, AsyncGenRequest, GeneratorStatus, Heap, PromiseState, Value};

pub fn next(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let gen_val = args.first().cloned().unwrap_or(Value::Undefined);
    let sent_value = args.get(1).cloned().unwrap_or(Value::Undefined);
    let gen_id = match gen_val {
        Value::Generator(id) => id,
        _ => {
            return Err(BuiltinError::Throw(Value::String(
                JsStr::from("TypeError: not a generator".to_string(),
            ))));
        }
    };
    if let Some(step) = async_request(gen_id, AsyncGenKind::Next, sent_value.clone(), ctx.heap) {
        return native_call::run(step, ctx.heap);
    }
    Err(BuiltinError::ResumeGenerator { gen_id, sent_value, throwing: false })
}

pub fn generator_return(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let gen_val = args.first().cloned().unwrap_or(Value::Undefined);
    let return_value = args.get(1).cloned().unwrap_or(Value::Undefined);
    let gen_id = match gen_val {
        Value::Generator(id) => id,
        _ => {
            return Err(BuiltinError::Throw(Value::String(
                JsStr::from("TypeError: not a generator".to_string(),
            ))));
        }
    };
    if let Some(step) = async_request(gen_id, AsyncGenKind::Return, return_value.clone(), ctx.heap) {
        return native_call::run(step, ctx.heap);
    }
    if let Some(gs) = ctx.heap.get_generator_mut(gen_id)
        && matches!(gs.status, GeneratorStatus::Suspended | GeneratorStatus::Running)
    {
        // The `yield` it is paused at returns, running any `finally` first.
        gs.return_pending = true;
        return Err(BuiltinError::ResumeGenerator { gen_id, sent_value: return_value, throwing: false });
    }
    if let Some(gs) = ctx.heap.get_generator_mut(gen_id) {
        gs.status = crate::runtime::GeneratorStatus::Completed;
    }
    let result_obj = ctx.heap.alloc_object();
    ctx.heap.set_prop(result_obj, "value", return_value);
    ctx.heap.set_prop(result_obj, "done", Value::Bool(true));
    Ok(Value::Object(result_obj))
}

pub fn generator_throw(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let gen_val = args.first().cloned().unwrap_or(Value::Undefined);
    let thrown = args.get(1).cloned().unwrap_or(Value::Undefined);
    let gen_id = match gen_val {
        Value::Generator(id) => id,
        _ => {
            return Err(BuiltinError::Throw(Value::String(
                JsStr::from("TypeError: not a generator".to_string(),
            ))));
        }
    };
    if let Some(step) = async_request(gen_id, AsyncGenKind::Throw, thrown.clone(), ctx.heap) {
        return native_call::run(step, ctx.heap);
    }
    Err(BuiltinError::ResumeGenerator { gen_id, sent_value: thrown, throwing: true })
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
        return NativeStep::Call {
            callee: Value::BoundBuiltin(resume, Box::new(Value::Generator(gen_id)), false),
            this_arg: Value::Undefined,
            args: vec![front.value],
            then: Box::new(move |_, _| NativeStep::Done(result)),
        };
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
        heap.enqueue_microtask(Value::BoundBuiltin(drain, Box::new(Value::Generator(gen_id)), false));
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
