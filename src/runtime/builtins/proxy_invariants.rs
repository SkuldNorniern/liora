//! What a proxy's trap result must satisfy against its target, and how a trap's answer reads.
use super::native_call::NativeStep;
use super::{error, is_truthy, to_prop_key_with_heap};
use crate::fast_hash::HashSet;
use crate::runtime::{Heap, JsStr, Value};

/// The longest `ownKeys` answer that gets read: a trap can claim any length.
const MOST_KEYS: usize = 1 << 24;

struct TargetDescriptor {
    value: Value,
    getter: Value,
    setter: Value,
    accessor: bool,
    writable: bool,
    enumerable: bool,
    configurable: bool,
}

fn target_descriptor(target: &Value, key: &str, heap: &mut Heap) -> Option<TargetDescriptor> {
    let found = super::object::get_own_property_descriptor(&[target.clone(), Value::String(JsStr::from_carrier(&key))], heap);
    let Value::Object(id) = found else { return None };
    let flag = |name: &str, heap: &Heap| is_truthy(&heap.get_prop(id, name));
    let accessor = heap.object_has_own_property(id, "get");
    Some(TargetDescriptor {
        value: heap.get_prop(id, "value"),
        getter: heap.get_prop(id, "get"),
        setter: heap.get_prop(id, "set"),
        accessor,
        writable: flag("writable", heap),
        enumerable: flag("enumerable", heap),
        configurable: flag("configurable", heap),
    })
}

fn extensible(target: &Value, heap: &mut Heap) -> bool {
    matches!(super::object::is_extensible(&[target.clone()], heap), Value::Bool(true))
}

fn violation(heap: &mut Heap, trap: &str, what: &str) -> NativeStep {
    let message = format!("'{trap}' on proxy: {what}");
    NativeStep::Throw(error::type_error(&[Value::String(JsStr::from(message))], heap))
}

fn same(a: &Value, b: &Value) -> bool {
    super::object::same_value(a, b)
}

/// Checks the answer of trap `trap` (called with `trap_args`, target first) and returns what the
/// operation answers: a boolean for the status traps.
pub(crate) fn check(trap: &str, trap_args: &[Value], result: Value, heap: &mut Heap) -> NativeStep {
    let target = trap_args[0].clone();
    let key = trap_args.get(1).map(|key| to_prop_key_with_heap(key, heap)).unwrap_or_default();
    match trap {
        "get" => {
            if let Some(desc) = target_descriptor(&target, &key, heap)
                && !desc.configurable
            {
                if !desc.accessor && !desc.writable && !same(&result, &desc.value) {
                    return violation(heap, trap, "the value must be the target's for a non-writable, non-configurable property");
                }
                if desc.accessor && matches!(desc.getter, Value::Undefined) && !matches!(result, Value::Undefined) {
                    return violation(heap, trap, "the value must be undefined for an accessor without a getter");
                }
            }
            NativeStep::Done(result)
        }
        "set" => {
            let accepted = is_truthy(&result);
            if accepted
                && let Some(desc) = target_descriptor(&target, &key, heap)
                && !desc.configurable
            {
                let value = trap_args.get(2).cloned().unwrap_or(Value::Undefined);
                if !desc.accessor && !desc.writable && !same(&value, &desc.value) {
                    return violation(heap, trap, "cannot change a non-writable, non-configurable property");
                }
                if desc.accessor && matches!(desc.setter, Value::Undefined) {
                    return violation(heap, trap, "cannot set an accessor without a setter");
                }
            }
            NativeStep::Done(Value::Bool(accepted))
        }
        "has" => {
            let present = is_truthy(&result);
            if !present && let Some(desc) = target_descriptor(&target, &key, heap) {
                if !desc.configurable {
                    return violation(heap, trap, "a non-configurable property cannot be reported missing");
                }
                if !extensible(&target, heap) {
                    return violation(heap, trap, "a property of a non-extensible target cannot be reported missing");
                }
            }
            NativeStep::Done(Value::Bool(present))
        }
        "deleteProperty" => {
            let deleted = is_truthy(&result);
            if deleted && let Some(desc) = target_descriptor(&target, &key, heap) {
                if !desc.configurable {
                    return violation(heap, trap, "a non-configurable property cannot be reported deleted");
                }
                if !extensible(&target, heap) {
                    return violation(heap, trap, "a property of a non-extensible target cannot be reported deleted");
                }
            }
            NativeStep::Done(Value::Bool(deleted))
        }
        "defineProperty" => {
            let defined = is_truthy(&result);
            if !defined {
                return NativeStep::Done(Value::Bool(false));
            }
            let Value::Object(wanted) = trap_args.get(2).cloned().unwrap_or(Value::Undefined) else { return NativeStep::Done(Value::Bool(true)) };
            let setting_non_configurable = heap.object_has_own_property(wanted, "configurable") && !is_truthy(&heap.get_prop(wanted, "configurable"));
            match target_descriptor(&target, &key, heap) {
                None => {
                    if !extensible(&target, heap) {
                        return violation(heap, trap, "cannot add a property to a non-extensible target");
                    }
                    if setting_non_configurable {
                        return violation(heap, trap, "cannot report a missing property as non-configurable");
                    }
                }
                Some(desc) => {
                    if setting_non_configurable && desc.configurable {
                        return violation(heap, trap, "cannot report a configurable property as non-configurable");
                    }
                    if !desc.accessor && !desc.configurable && desc.writable && heap.object_has_own_property(wanted, "writable") && !is_truthy(&heap.get_prop(wanted, "writable")) {
                        return violation(heap, trap, "cannot report a writable, non-configurable property as non-writable");
                    }
                    if !desc.configurable {
                        let wants_configurable = heap.object_has_own_property(wanted, "configurable") && is_truthy(&heap.get_prop(wanted, "configurable"));
                        let wants_enumerable_change = heap.object_has_own_property(wanted, "enumerable") && is_truthy(&heap.get_prop(wanted, "enumerable")) != desc.enumerable;
                        let wants_other_kind = if desc.accessor { heap.object_has_own_property(wanted, "value") || heap.object_has_own_property(wanted, "writable") } else { heap.object_has_own_property(wanted, "get") || heap.object_has_own_property(wanted, "set") };
                        let differs = |name: &str, current: &Value, heap: &Heap| heap.object_has_own_property(wanted, name) && !same(&heap.get_prop(wanted, name), current);
                        let wants_other_kind = wants_other_kind
                            || if desc.accessor {
                                differs("get", &desc.getter, heap) || differs("set", &desc.setter, heap)
                            } else {
                                !desc.writable && (differs("value", &desc.value, heap) || is_truthy(&heap.get_prop(wanted, "writable")))
                            };
                        if wants_configurable || wants_enumerable_change || wants_other_kind {
                            return violation(heap, trap, "the descriptor is not compatible with the target's");
                        }
                    }
                }
            }
            NativeStep::Done(Value::Bool(true))
        }
        "getOwnPropertyDescriptor" => {
            let described = match &result {
                Value::Undefined => None,
                Value::Object(id) => Some(*id),
                _ => return violation(heap, trap, "the result must be an object or undefined"),
            };
            let current = target_descriptor(&target, &key, heap);
            let Some(id) = described else {
                if let Some(desc) = current {
                    if !desc.configurable {
                        return violation(heap, trap, "a non-configurable property cannot be reported missing");
                    }
                    if !extensible(&target, heap) {
                        return violation(heap, trap, "a property of a non-extensible target cannot be reported missing");
                    }
                }
                return NativeStep::Done(Value::Undefined);
            };
            let configurable = is_truthy(&heap.get_prop(id, "configurable"));
            let has_get_or_set = heap.object_has_property(id, "get") || heap.object_has_property(id, "set");
            let has_value_or_writable = heap.object_has_property(id, "value") || heap.object_has_property(id, "writable");
            if has_get_or_set && has_value_or_writable {
                return violation(heap, trap, "the result is not a valid property descriptor");
            }
            match current {
                None => {
                    if !extensible(&target, heap) {
                        return violation(heap, trap, "cannot report a new property of a non-extensible target");
                    }
                    if !configurable {
                        return violation(heap, trap, "cannot report a missing property as non-configurable");
                    }
                }
                Some(desc) => {
                    if !configurable && desc.configurable {
                        return violation(heap, trap, "cannot report a configurable property as non-configurable");
                    }
                    if !configurable && !has_get_or_set && !is_truthy(&heap.get_prop(id, "writable")) && !desc.accessor && desc.writable {
                        return violation(heap, trap, "cannot report a writable property as non-writable and non-configurable");
                    }
                }
            }
            let complete = heap.alloc_object();
            if has_get_or_set {
                heap.set_prop(complete, "get", heap.get_prop(id, "get"));
                heap.set_prop(complete, "set", heap.get_prop(id, "set"));
            } else {
                heap.set_prop(complete, "value", heap.get_prop(id, "value"));
                let writable = Value::Bool(is_truthy(&heap.get_prop(id, "writable")));
                heap.set_prop(complete, "writable", writable);
            }
            let enumerable = Value::Bool(is_truthy(&heap.get_prop(id, "enumerable")));
            heap.set_prop(complete, "enumerable", enumerable);
            heap.set_prop(complete, "configurable", Value::Bool(configurable));
            NativeStep::Done(Value::Object(complete))
        }
        "getPrototypeOf" => {
            if !matches!(result, Value::Null) && !super::native_call::is_object(&result) {
                return violation(heap, trap, "the result must be an object or null");
            }
            if !extensible(&target, heap) {
                let actual = super::object::get_prototype_of(&[target], heap);
                if !same(&actual, &result) {
                    return violation(heap, trap, "the result must be the prototype of a non-extensible target");
                }
            }
            NativeStep::Done(result)
        }
        "setPrototypeOf" => {
            let accepted = is_truthy(&result);
            if accepted
                && matches!(&target, Value::Object(id) if heap.is_proxy_object(*id))
                && let Some(is_extensible) = super::resolve("Object", "isExtensible")
            {
                let wanted = trap_args.get(1).cloned().unwrap_or(Value::Undefined);
                return NativeStep::call_with(Value::Builtin(is_extensible), Value::Undefined, vec![target.clone()], vec![target, wanted], proto_after_extensible);
            }
            if accepted && !extensible(&target, heap) {
                let actual = super::object::get_prototype_of(&[target], heap);
                if !same(&actual, trap_args.get(1).unwrap_or(&Value::Undefined)) {
                    return violation(heap, trap, "cannot change the prototype of a non-extensible target");
                }
            }
            NativeStep::Done(Value::Bool(accepted))
        }
        "isExtensible" => {
            let answer = is_truthy(&result);
            if answer != extensible(&target, heap) {
                return violation(heap, trap, "the result must match the target's extensibility");
            }
            NativeStep::Done(Value::Bool(answer))
        }
        "preventExtensions" => {
            let answer = is_truthy(&result);
            if answer && extensible(&target, heap) {
                return violation(heap, trap, "the target is still extensible");
            }
            NativeStep::Done(Value::Bool(answer))
        }
        "ownKeys" => own_keys(&target, result, heap),
        _ => NativeStep::Done(result),
    }
}

fn proto_after_extensible(state: Vec<Value>, answer: Value, _heap: &mut Heap) -> NativeStep {
    if is_truthy(&answer) {
        return NativeStep::Done(Value::Bool(true));
    }
    let Some(get_prototype) = super::resolve("Object", "getPrototypeOf") else { return NativeStep::Done(Value::Bool(true)) };
    let target = state[0].clone();
    NativeStep::call_with(Value::Builtin(get_prototype), Value::Undefined, vec![target], state, |state, actual, heap| {
        if same(&actual, &state[1]) {
            NativeStep::Done(Value::Bool(true))
        } else {
            violation(heap, "setPrototypeOf", "cannot change the prototype of a non-extensible target")
        }
    })
}

fn own_keys(target: &Value, result: Value, heap: &mut Heap) -> NativeStep {
    let listed: Vec<Value> = match &result {
        Value::Array(id) => heap.array_elements(*id).map(<[Value]>::to_vec).unwrap_or_default(),
        Value::Object(id) => {
            let length = super::to_number(&heap.get_prop(*id, "length"));
            let length = if length > 0.0 { length as usize } else { 0 };
            if length > MOST_KEYS {
                return NativeStep::Throw(error::range_error(&[Value::String(JsStr::from("'ownKeys' on proxy: the result is too long"))], heap));
            }
            (0..length).map(|index| heap.get_prop(*id, &index.to_string())).collect()
        }
        _ => return violation(heap, "ownKeys", "the result must be an array-like object"),
    };
    let mut keys: HashSet<String> = HashSet::default();
    for value in &listed {
        if !matches!(value, Value::String(_) | Value::Symbol(_)) {
            return violation(heap, "ownKeys", "every key must be a string or a symbol");
        }
        let key = to_prop_key_with_heap(value, heap);
        if !keys.insert(key) {
            return violation(heap, "ownKeys", "the result must not repeat a key");
        }
    }
    let own = own_key_list(target, heap);
    let closed = !extensible(target, heap);
    for key in &own {
        let must = closed || target_descriptor(target, key, heap).is_some_and(|desc| !desc.configurable);
        if must && !keys.contains(key) {
            return violation(heap, "ownKeys", "the result must list every non-configurable key of the target");
        }
    }
    if closed && keys.len() > own.iter().filter(|key| keys.contains(*key)).count() {
        return violation(heap, "ownKeys", "the result must not add keys to a non-extensible target");
    }
    let array = heap.alloc_array();
    heap.array_push_values(array, &listed);
    NativeStep::Done(Value::Array(array))
}

fn own_key_list(target: &Value, heap: &mut Heap) -> Vec<String> {
    let names = super::object::object_descriptors::get_own_property_names(&[target.clone()], heap);
    let symbols = super::object::object_descriptors::get_own_property_symbols(&[target.clone()], heap);
    let mut out = Vec::new();
    for list in [names, symbols] {
        if let Value::Array(id) = list {
            for value in heap.array_elements(id).map(<[Value]>::to_vec).unwrap_or_default() {
                out.push(to_prop_key_with_heap(&value, heap));
            }
        }
    }
    out
}
