//! `Map`, `Set`, `WeakMap` and `WeakSet`: constructors, methods and
//! iterators over the heap's keyed tables (`heap::collections`).
use crate::runtime::JsStr;

use std::rc::Rc;

use super::native_call;
use super::{BuiltinContext, BuiltinError, error, is_callable_value};
use crate::runtime::heap::collections::can_be_held_weakly;
use crate::runtime::{Heap, Value};

fn type_error(heap: &mut Heap, message: &str) -> BuiltinError {
    BuiltinError::Throw(error::type_error(&[Value::String(JsStr::from(message.to_string()))], heap))
}

fn map_id(args: &[Value], heap: &mut Heap, method: &str) -> Result<usize, BuiltinError> {
    match args.first() {
        Some(Value::Map(id)) => Ok(*id),
        _ => Err(type_error(heap, &format!("Map.prototype.{method} called on incompatible receiver"))),
    }
}

fn set_id(args: &[Value], heap: &mut Heap, method: &str) -> Result<usize, BuiltinError> {
    match args.first() {
        Some(Value::Set(id)) => Ok(*id),
        _ => Err(type_error(heap, &format!("Set.prototype.{method} called on incompatible receiver"))),
    }
}

fn arg(args: &[Value], index: usize) -> Value {
    args.get(index).cloned().unwrap_or(Value::Undefined)
}

/// The key and value of a `[key, value]` entry from a Map's source.
fn entry_parts(entry: &Value, heap: &Heap) -> Option<(Value, Value)> {
    match entry {
        Value::Array(id) => {
            let elements = heap.array_elements(*id).unwrap_or(&[]);
            Some((elements.first().cloned().unwrap_or(Value::Undefined), elements.get(1).cloned().unwrap_or(Value::Undefined)))
        }
        Value::Object(id) => Some((heap.get_prop(*id, "0"), heap.get_prop(*id, "1"))),
        _ => None,
    }
}

fn construct_map(args: &[Value], ctx: &mut BuiltinContext, weak: bool) -> Result<Value, BuiltinError> {
    let id = ctx.heap.alloc_map();
    if let Some(table) = ctx.heap.map_table_mut(id) {
        table.weak = weak;
    }
    let source = arg(args, 0);
    if matches!(source, Value::Undefined | Value::Null) {
        return Ok(Value::Map(id));
    }
    let items = native_call::Items::new(
        vec![Value::Map(id), Value::Bool(weak)],
        |heap, state, entry| {
            let (Some(Value::Map(id)), Some(Value::Bool(weak))) = (state.first().cloned(), state.get(1).cloned()) else { return Ok(()) };
            let Some((key, value)) = entry_parts(&entry, heap) else {
                return Err(error::type_error(&[Value::String(JsStr::from("Iterator value is not an entry object".to_string()))], heap));
            };
            if weak && !can_be_held_weakly(&key) {
                return Err(error::type_error(&[Value::String(JsStr::from("Invalid value used as weak map key".to_string()))], heap));
            }
            heap.map_set(id, key, value);
            Ok(())
        },
        |_, state| state.into_iter().next().unwrap_or(Value::Undefined),
    );
    let step = native_call::for_each_value(source, ctx.heap, items);
    native_call::run(step, ctx.heap)
}

fn construct_set(args: &[Value], ctx: &mut BuiltinContext, weak: bool) -> Result<Value, BuiltinError> {
    let id = ctx.heap.alloc_set();
    if let Some(table) = ctx.heap.set_table_mut(id) {
        table.weak = weak;
    }
    let source = arg(args, 0);
    if matches!(source, Value::Undefined | Value::Null) {
        return Ok(Value::Set(id));
    }
    let items = native_call::Items::new(
        vec![Value::Set(id), Value::Bool(weak)],
        |heap, state, value| {
            let (Some(Value::Set(id)), Some(Value::Bool(weak))) = (state.first().cloned(), state.get(1).cloned()) else { return Ok(()) };
            if weak && !can_be_held_weakly(&value) {
                return Err(error::type_error(&[Value::String(JsStr::from("Invalid value used in weak set".to_string()))], heap));
            }
            heap.set_add(id, value);
            Ok(())
        },
        |_, state| state.into_iter().next().unwrap_or(Value::Undefined),
    );
    let step = native_call::for_each_value(source, ctx.heap, items);
    native_call::run(step, ctx.heap)
}

pub fn map_construct(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    construct_map(args, ctx, false)
}
pub fn weak_map_construct(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    construct_map(args, ctx, true)
}
pub fn set_construct(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    construct_set(args, ctx, false)
}
pub fn weak_set_construct(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    construct_set(args, ctx, true)
}

pub fn map_get(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let id = map_id(args, ctx.heap, "get")?;
    Ok(ctx.heap.map_get(id, &arg(args, 1)))
}

pub fn map_set(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let id = map_id(args, ctx.heap, "set")?;
    let key = arg(args, 1);
    if ctx.heap.map_table(id).is_some_and(|t| t.weak) && !can_be_held_weakly(&key) {
        return Err(type_error(ctx.heap, "Invalid value used as weak map key"));
    }
    ctx.heap.map_set(id, key, arg(args, 2));
    Ok(args[0].clone())
}

pub fn map_has(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let id = map_id(args, ctx.heap, "has")?;
    Ok(Value::Bool(ctx.heap.map_has(id, &arg(args, 1))))
}

pub fn map_delete(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let id = map_id(args, ctx.heap, "delete")?;
    Ok(Value::Bool(ctx.heap.map_table_mut(id).is_some_and(|t| t.delete(&arg(args, 1)))))
}

pub fn map_clear(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let id = map_id(args, ctx.heap, "clear")?;
    if let Some(table) = ctx.heap.map_table_mut(id) {
        table.clear();
    }
    Ok(Value::Undefined)
}

pub fn set_add(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let id = set_id(args, ctx.heap, "add")?;
    let value = arg(args, 1);
    if ctx.heap.set_table(id).is_some_and(|t| t.weak) && !can_be_held_weakly(&value) {
        return Err(type_error(ctx.heap, "Invalid value used in weak set"));
    }
    ctx.heap.set_add(id, value);
    Ok(args[0].clone())
}

pub fn set_has(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let id = set_id(args, ctx.heap, "has")?;
    Ok(Value::Bool(ctx.heap.set_has(id, &arg(args, 1))))
}

pub fn set_delete(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let id = set_id(args, ctx.heap, "delete")?;
    Ok(Value::Bool(ctx.heap.set_table_mut(id).is_some_and(|t| t.delete(&arg(args, 1)))))
}

pub fn set_clear(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let id = set_id(args, ctx.heap, "clear")?;
    if let Some(table) = ctx.heap.set_table_mut(id) {
        table.clear();
    }
    Ok(Value::Undefined)
}

/// `has` for either kind, as the `x.has(k)` shortcut compiles.
pub fn collection_has(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    match args.first() {
        Some(Value::Set(_)) => set_has(args, ctx),
        _ => map_has(args, ctx),
    }
}

/// `forEach(callback, thisArg)` over the entries, live: entries added
/// during the loop are visited.
fn for_each(target: Value, args: &[Value], ctx: &mut BuiltinContext, method: &str) -> Result<Value, BuiltinError> {
    let callee = arg(args, 1);
    if !is_callable_value(&callee, ctx.heap) {
        return Err(type_error(ctx.heap, &format!("{method}: callback is not a function")));
    }
    let step = live_step(target, callee, arg(args, 2), 0, ctx.heap);
    native_call::run(step, ctx.heap)
}

fn live_step(target: Value, callee: Value, this_arg: Value, position: usize, heap: &mut Heap) -> native_call::NativeStep {
    let table = match &target {
        Value::Map(id) => heap.map_table(*id),
        Value::Set(id) => heap.set_table(*id),
        _ => None,
    };
    let Some((at, key, value)) = table.and_then(|t| t.next_from(position)).map(|(at, k, v)| (at, k.clone(), v.clone())) else {
        return native_call::NativeStep::Done(Value::Undefined);
    };
    let call_args = match &target {
        Value::Set(_) => vec![key.clone(), key, target.clone()],
        _ => vec![value, key, target.clone()],
    };
    native_call::NativeStep::Repeat {
        callee: callee.clone(),
        this_arg: this_arg.clone(),
        args: call_args,
        then: Box::new(LiveWalk { target, callee, this_arg, next: at + 1 }),
    }
}

struct LiveWalk {
    target: Value,
    callee: Value,
    this_arg: Value,
    next: usize,
}

impl native_call::Turns for LiveWalk {
    fn turn(self: Box<Self>, _: Value, heap: &mut Heap) -> native_call::NativeStep {
        live_step(self.target, self.callee, self.this_arg, self.next, heap)
    }

    fn held(&self, out: &mut Vec<Value>) -> bool {
        out.extend([self.target.clone(), self.callee.clone(), self.this_arg.clone()]);
        true
    }

    fn walks(&self, out: &mut Vec<Value>) {
        out.push(self.target.clone());
    }
}

pub fn map_for_each(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let id = map_id(args, ctx.heap, "forEach")?;
    for_each(Value::Map(id), args, ctx, "Map.prototype.forEach")
}

pub fn set_for_each(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let id = set_id(args, ctx.heap, "forEach")?;
    for_each(Value::Set(id), args, ctx, "Set.prototype.forEach")
}


/// `get Map.prototype.size`.
pub fn map_get_size(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let id = map_id(args, ctx.heap, "size")?;
    Ok(Value::Int(ctx.heap.map_size(id) as i32))
}

/// `get Set.prototype.size`.
pub fn set_get_size(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let id = set_id(args, ctx.heap, "size")?;
    Ok(Value::Int(ctx.heap.set_size(id) as i32))
}
