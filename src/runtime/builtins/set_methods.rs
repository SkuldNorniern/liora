//! The set-algebra methods of `Set.prototype` (`union`, `intersection`,
//! `difference`, `symmetricDifference`, `isSubsetOf`, `isSupersetOf`,
//! `isDisjointFrom`). The other argument is read as a set-like record: its
//! `size`, `has` and `keys` are used, and `has` and the keys iterator may be
//! script, so the methods run as continuations of [`NativeStep`].
use crate::runtime::JsStr;

use std::collections::VecDeque;
use std::rc::Rc;

use super::native_call::NativeStep;
use super::{BuiltinContext, BuiltinError, error, is_callable_value, is_truthy, to_number};
use crate::runtime::{Heap, Value};
use crate::vm::props::resolve_get_prop;

/// What a method continues with once it has handled one element.
type Cont = Box<dyn FnOnce(&mut Heap) -> NativeStep>;
/// Handles one element: the iterator it came from (`Undefined` for a
/// snapshot), the element, and the continuation for the next one.
type Body = Rc<dyn Fn(&Value, Value, Cont, &mut Heap) -> NativeStep>;
type Finish = Rc<dyn Fn(&mut Heap) -> Value>;

/// Where the elements come from: a list copied up front, or a keys iterator.
enum Source {
    Snapshot(VecDeque<Value>),
    Iter { iterator: Value, next: Value },
}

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

/// Runs `body` on each element of `source`, then `finish`.
fn drive(source: Source, body: Body, finish: Finish, heap: &mut Heap) -> NativeStep {
    match source {
        Source::Snapshot(mut items) => match items.pop_front() {
            None => NativeStep::Done(finish(heap)),
            Some(value) => {
                let (next_body, next_finish) = (body.clone(), finish.clone());
                let cont: Cont = Box::new(move |heap| drive(Source::Snapshot(items), next_body, next_finish, heap));
                body(&Value::Undefined, value, cont, heap)
            }
        },
        Source::Iter { iterator, next } => NativeStep::Call {
            callee: next.clone(),
            this_arg: iterator.clone(),
            args: Vec::new(),
            then: Box::new(move |result, heap| {
                let Value::Object(result_id) = result else {
                    return throw_step(heap, "iterator result is not an object");
                };
                if is_truthy(&heap.get_prop(result_id, "done")) {
                    return NativeStep::Done(finish(heap));
                }
                let value = normalize(heap.get_prop(result_id, "value"));
                let current = iterator.clone();
                let (next_body, next_finish) = (body.clone(), finish.clone());
                let cont: Cont = Box::new(move |heap| {
                    drive(Source::Iter { iterator, next }, next_body, next_finish, heap)
                });
                body(&current, value, cont, heap)
            }),
        },
    }
}

/// Calls `keys()` on the record and hands the iterator to `k`.
fn with_keys(record: &SetRecord, k: Box<dyn FnOnce(Source, &mut Heap) -> NativeStep>) -> NativeStep {
    NativeStep::Call {
        callee: record.keys.clone(),
        this_arg: record.object.clone(),
        args: Vec::new(),
        then: Box::new(move |iterator, heap| {
            if !is_object(&iterator) {
                return throw_step(heap, "keys() must return an object");
            }
            let next = resolve_get_prop(&iterator, "next", None, heap);
            if !is_callable_value(&next, heap) {
                return throw_step(heap, "iterator.next is not a function");
            }
            k(Source::Iter { iterator, next }, heap)
        }),
    }
}

/// Calls `other.has(value)` and hands the boolean result to `k`.
fn call_has(record: &SetRecord, value: Value, k: Box<dyn FnOnce(bool, &mut Heap) -> NativeStep>) -> NativeStep {
    NativeStep::Call {
        callee: record.has.clone(),
        this_arg: record.object.clone(),
        args: vec![value],
        then: Box::new(move |result, heap| k(is_truthy(&result), heap)),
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

fn other_record(args: &[Value], heap: &mut Heap) -> Result<Rc<SetRecord>, BuiltinError> {
    let other = args.get(1).cloned().unwrap_or(Value::Undefined);
    get_set_record(&other, heap).map(Rc::new).map_err(BuiltinError::Throw)
}

fn snapshot(heap: &Heap, set: usize) -> Source {
    Source::Snapshot(heap.set_values(set).into())
}

fn finish_with(value: Value) -> Finish {
    Rc::new(move |_| value.clone())
}

pub fn union(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let this = receiver(args, ctx.heap, "union")?;
    let record = other_record(args, ctx.heap)?;
    let result = ctx.heap.alloc_set();
    for value in ctx.heap.set_values(this) {
        ctx.heap.set_add(result, value);
    }
    let body: Body = Rc::new(move |_, value, cont, heap| {
        heap.set_add(result, value);
        cont(heap)
    });
    let finish: Finish = Rc::new(move |_| Value::Set(result));
    let step = with_keys(&record, Box::new(move |source, heap| drive(source, body, finish, heap)));
    super::native_call::run(step, ctx.heap)
}

pub fn intersection(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let this = receiver(args, ctx.heap, "intersection")?;
    let record = other_record(args, ctx.heap)?;
    let result = ctx.heap.alloc_set();
    let finish = finish_with(Value::Set(result));
    let step = if ctx.heap.set_size(this) as f64 <= record.size {
        let source = snapshot(ctx.heap, this);
        let body: Body = Rc::new(move |_, value, cont, _| {
            let keep = value.clone();
            call_has(&record, value, Box::new(move |in_other, heap| {
                if in_other && !heap.set_has(result, &keep) {
                    heap.set_add(result, keep);
                }
                cont(heap)
            }))
        });
        drive(source, body, finish, ctx.heap)
    } else {
        let body: Body = Rc::new(move |_, value, cont, heap| {
            if heap.set_has(this, &value) && !heap.set_has(result, &value) {
                heap.set_add(result, value);
            }
            cont(heap)
        });
        with_keys(&record, Box::new(move |source, heap| drive(source, body, finish, heap)))
    };
    super::native_call::run(step, ctx.heap)
}

pub fn difference(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let this = receiver(args, ctx.heap, "difference")?;
    let record = other_record(args, ctx.heap)?;
    let result = ctx.heap.alloc_set();
    for value in ctx.heap.set_values(this) {
        ctx.heap.set_add(result, value);
    }
    let finish = finish_with(Value::Set(result));
    let step = if ctx.heap.set_size(this) as f64 <= record.size {
        let source = snapshot(ctx.heap, this);
        let body: Body = Rc::new(move |_, value, cont, _| {
            let found = value.clone();
            call_has(&record, value, Box::new(move |in_other, heap| {
                if in_other {
                    if let Some(table) = heap.set_table_mut(result) {
                        table.delete(&found);
                    }
                }
                cont(heap)
            }))
        });
        drive(source, body, finish, ctx.heap)
    } else {
        let body: Body = Rc::new(move |_, value, cont, heap| {
            if let Some(table) = heap.set_table_mut(result) {
                table.delete(&value);
            }
            cont(heap)
        });
        with_keys(&record, Box::new(move |source, heap| drive(source, body, finish, heap)))
    };
    super::native_call::run(step, ctx.heap)
}

pub fn symmetric_difference(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let this = receiver(args, ctx.heap, "symmetricDifference")?;
    let record = other_record(args, ctx.heap)?;
    let result = ctx.heap.alloc_set();
    for value in ctx.heap.set_values(this) {
        ctx.heap.set_add(result, value);
    }
    let body: Body = Rc::new(move |_, value, cont, heap| {
        let in_result = heap.set_has(result, &value);
        if heap.set_has(this, &value) {
            if in_result && let Some(table) = heap.set_table_mut(result) {
                table.delete(&value);
            }
        } else if !in_result {
            heap.set_add(result, value);
        }
        cont(heap)
    });
    let finish = finish_with(Value::Set(result));
    let step = with_keys(&record, Box::new(move |source, heap| drive(source, body, finish, heap)));
    super::native_call::run(step, ctx.heap)
}

pub fn is_subset_of(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let this = receiver(args, ctx.heap, "isSubsetOf")?;
    let record = other_record(args, ctx.heap)?;
    if ctx.heap.set_size(this) as f64 > record.size {
        return Ok(Value::Bool(false));
    }
    let body: Body = Rc::new(move |_, value, cont, _| {
        call_has(&record, value, Box::new(move |in_other, heap| {
            if in_other { cont(heap) } else { NativeStep::Done(Value::Bool(false)) }
        }))
    });
    let step = drive(snapshot(ctx.heap, this), body, finish_with(Value::Bool(true)), ctx.heap);
    super::native_call::run(step, ctx.heap)
}

pub fn is_superset_of(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let this = receiver(args, ctx.heap, "isSupersetOf")?;
    let record = other_record(args, ctx.heap)?;
    if (ctx.heap.set_size(this) as f64) < record.size {
        return Ok(Value::Bool(false));
    }
    let body: Body = Rc::new(move |iterator, value, cont, heap| {
        if heap.set_has(this, &value) {
            return cont(heap);
        }
        let iterator = iterator.clone();
        close_then(iterator, Box::new(|_| NativeStep::Done(Value::Bool(false))), heap)
    });
    let finish = finish_with(Value::Bool(true));
    let step = with_keys(&record, Box::new(move |source, heap| drive(source, body, finish, heap)));
    super::native_call::run(step, ctx.heap)
}

pub fn is_disjoint_from(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let this = receiver(args, ctx.heap, "isDisjointFrom")?;
    let record = other_record(args, ctx.heap)?;
    let finish = finish_with(Value::Bool(true));
    let step = if ctx.heap.set_size(this) as f64 <= record.size {
        let body: Body = Rc::new(move |_, value, cont, _| {
            call_has(&record, value, Box::new(move |in_other, heap| {
                if in_other { NativeStep::Done(Value::Bool(false)) } else { cont(heap) }
            }))
        });
        drive(snapshot(ctx.heap, this), body, finish, ctx.heap)
    } else {
        let body: Body = Rc::new(move |iterator, value, cont, heap| {
            if !heap.set_has(this, &value) {
                return cont(heap);
            }
            let iterator = iterator.clone();
            close_then(iterator, Box::new(|_| NativeStep::Done(Value::Bool(false))), heap)
        });
        with_keys(&record, Box::new(move |source, heap| drive(source, body, finish, heap)))
    };
    super::native_call::run(step, ctx.heap)
}
