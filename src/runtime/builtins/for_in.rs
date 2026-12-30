//! What a `for (key in value)` loop visits.

use super::object::{own_enumerable_entries, visible_object_keys};
use super::proxy::is_proxy_object;
use crate::runtime::heap::Heap;
use crate::runtime::{JsStr, Value};

/// The keys of the loop: the value's own enumerable keys, then those of its
/// prototypes that nothing nearer shadows.
pub fn keys(args: &[Value], heap: &mut Heap) -> Value {
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    let mut found: Vec<String> = match &value {
        Value::Object(id) => visible_object_keys(heap, *id),
        Value::Undefined | Value::Null => Vec::new(),
        Value::Map(_) | Value::Set(_) | Value::Date(_) | Value::Promise(_) | Value::Generator(_) => {
            heap.exotic_object(&value).map(|id| visible_object_keys(heap, id)).unwrap_or_default()
        }
        other => own_enumerable_entries(heap, other).into_iter().map(|(key, _)| key).collect(),
    };
    let mut nearer = match &value {
        Value::Object(id) => vec![*id],
        Value::BoundFunction(bound) => vec![bound.object],
        _ => Vec::new(),
    };
    let mut current = match &value {
        Value::Object(id) => heap.get_proto(*id),
        Value::Array(_) => heap.setter_holder(&value, ""),
        Value::Function(_) | Value::DynamicFunction(_) => heap.function_holder(&value).and_then(|id| heap.get_proto(id)),
        Value::Map(_) | Value::Set(_) | Value::Date(_) | Value::Promise(_) | Value::Generator(_) => heap.exotic_prototype(&value).or_else(|| heap.built_in_prototype(&value)),
        Value::BoundFunction(bound) => heap.get_proto(bound.object),
        _ => None,
    };
    while let Some(id) = current {
        if is_proxy_object(&Value::Object(id), heap) || nearer.len() > 1000 {
            break;
        }
        if heap.may_enumerate(id) {
            let mut inherited = visible_object_keys(heap, id);
            if let Value::Array(array) = heap.chain_value(id) {
                inherited.extend(own_enumerable_entries(heap, &Value::Array(array)).into_iter().map(|(key, _)| key));
            }
            inherited.retain(|key| {
                !nearer.iter().any(|&id| heap.object_has_own_property(id, key)) && !matches!(&value, Value::Array(id) if heap.array_has_own_property(*id, key)) && !found.contains(key)
            });
            found.extend(inherited);
        }
        nearer.push(id);
        current = heap.get_proto(id);
    }
    let list = heap.alloc_array();
    for key in found {
        heap.array_push(list, Value::String(JsStr::from_carrier(&key)));
    }
    Value::Array(list)
}

/// Whether a key found at the start of the loop is still there.
pub fn live(args: &[Value], heap: &mut Heap) -> Value {
    let (Some(value), Some(Value::String(key))) = (args.first(), args.get(1)) else { return Value::Bool(true) };
    let key = &*key.carrier();
    Value::Bool(match value {
        Value::Object(id) => is_proxy_object(value, heap) || heap.object_has_property(*id, key),
        Value::Array(id) => {
            heap.array_has_own_property(*id, key) || heap.setter_holder(value, "").is_some_and(|id| heap.object_has_property(id, key))
        }
        Value::Function(_) | Value::DynamicFunction(_) => heap.function_holder(value).is_none_or(|id| heap.object_has_property(id, key)),
        _ => true,
    })
}
