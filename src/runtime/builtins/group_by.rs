//! `Object.groupBy(items, callback)` and `Map.groupBy(items, callback)`.
//! The items are collected first, then the callback runs on each one in
//! order; the groups are gathered in a Map table keyed by the callback's
//! result (as a property key for `Object.groupBy`).
use crate::runtime::JsStr;

use std::rc::Rc;

use super::array_callbacks::chain_then;
use super::native_call::{self, Each};
use super::{BuiltinContext, BuiltinError, error, is_callable_value};
use crate::runtime::{Heap, Value};
use crate::vm::ops::value_to_prop_key_with_heap;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Keying {
    /// `Object.groupBy`: keys are property keys, as strings.
    Property,
    /// `Map.groupBy`: keys compare by SameValueZero.
    Value,
}

pub fn object_group_by(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    group_by(args, ctx, Keying::Property)
}

pub fn map_group_by(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    group_by(args, ctx, Keying::Value)
}

fn group_by(args: &[Value], ctx: &mut BuiltinContext, keying: Keying) -> Result<Value, BuiltinError> {
    let items = args.first().cloned().unwrap_or(Value::Undefined);
    let callback = args.get(1).cloned().unwrap_or(Value::Undefined);
    if matches!(items, Value::Undefined | Value::Null) {
        return Err(BuiltinError::Throw(error::type_error(
            &[Value::String(JsStr::from("groupBy called on null or undefined".to_string()))],
            ctx.heap,
        )));
    }
    if !is_callable_value(&callback, ctx.heap) {
        return Err(BuiltinError::Throw(error::type_error(
            &[Value::String(JsStr::from("groupBy: callback is not a function".to_string()))],
            ctx.heap,
        )));
    }
    let collected = ctx.heap.alloc_array();
    let collect = native_call::for_each_value(
        items,
        ctx.heap,
        Rc::new(move |heap, value| {
            heap.array_push(collected, value);
            Ok(())
        }),
        Rc::new(move |_| Value::Array(collected)),
    );
    let next: native_call::NativeThen = Box::new(move |items, heap| {
        let values: Rc<[Value]> = match &items {
            Value::Array(id) => heap.array_elements(*id).unwrap_or(&[]).to_vec().into(),
            _ => Rc::from([]),
        };
        let count = values.len();
        let indexed = values.clone();
        // Each step pairs the element with the callback's key.
        let each = Each {
            callee: callback,
            this_arg: Value::Undefined,
            count,
            held: {
                let values = values.clone();
                Some(Rc::new(move |out: &Vec<(Value, Value)>, held: &mut Vec<Value>| {
                    held.extend(values.iter().cloned());
                    held.extend(out.iter().flat_map(|(element, key)| [element.clone(), key.clone()]));
                }))
            },
            args: Rc::new(move |_, _: &Vec<(Value, Value)>, n| {
                vec![indexed[n].clone(), Value::Int(n as i32)]
            }),
            step: Rc::new(move |_, out: &mut Vec<(Value, Value)>, n, key| {
                out.push((values[n].clone(), key));
                true
            }),
            finish: Rc::new(move |heap, pairs| group(heap, pairs, keying)),
        };
        each.start(Vec::with_capacity(count.min(1024)), heap)
    });
    let step = chain_then(collect, ctx.heap, next);
    native_call::run(step, ctx.heap)
}

/// Builds the grouped result from `(element, key)` pairs.
fn group(heap: &mut Heap, pairs: Vec<(Value, Value)>, keying: Keying) -> Value {
    // A Map table holds the groups; its keys are the normalized callback results.
    let table = heap.alloc_map();
    for (element, key) in pairs {
        let key = match keying {
            Keying::Property => Value::String(JsStr::from(value_to_prop_key_with_heap(&key, heap))),
            Keying::Value => match key {
                Value::Number(n) if n == 0.0 => Value::Int(0),
                other => other,
            },
        };
        let group = match heap.map_get(table, &key) {
            Value::Array(id) => id,
            _ => {
                let id = heap.alloc_array();
                heap.map_set(table, key.clone(), Value::Array(id));
                id
            }
        };
        heap.array_push(group, element);
    }
    match keying {
        Keying::Value => Value::Map(table),
        Keying::Property => {
            let object = heap.alloc_object_with_prototype(None);
            let keys: Vec<(String, Value)> = heap
                .map_table(table)
                .map(|t| t.iter().filter_map(|(k, v)| match k { Value::String(s) => Some((s.to_string(), v.clone())), _ => None }).collect())
                .unwrap_or_default();
            for (key, group) in keys {
                heap.set_prop(object, &key, group);
            }
            Value::Object(object)
        }
    }
}
