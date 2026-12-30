use crate::runtime::JsStr;
use crate::runtime::builtins;
use crate::runtime::builtins::internal;
use crate::runtime::heap::property_map::attr;
use crate::runtime::{Heap, Value};

use crate::runtime::builtins::property_descriptor::{self, Descriptor};
use crate::runtime::builtins::native_call::{self, NativeStep};
use super::{
    is_typed_array_constructor, to_prop_key_with_heap,
    visible_object_property_names,
};

fn create_data_descriptor(
    value: Value,
    writable: bool,
    enumerable: bool,
    configurable: bool,
    heap: &mut Heap,
) -> Value {
    let descriptor_id = heap.alloc_object();
    heap.set_prop(descriptor_id, "value", value);
    heap.set_prop(descriptor_id, "writable", Value::Bool(writable));
    heap.set_prop(descriptor_id, "enumerable", Value::Bool(enumerable));
    heap.set_prop(descriptor_id, "configurable", Value::Bool(configurable));
    Value::Object(descriptor_id)
}

fn create_accessor_descriptor(
    getter: Value,
    setter: Value,
    enumerable: bool,
    configurable: bool,
    heap: &mut Heap,
) -> Value {
    let descriptor_id = heap.alloc_object();
    heap.set_prop(descriptor_id, "get", getter);
    heap.set_prop(descriptor_id, "set", setter);
    heap.set_prop(descriptor_id, "enumerable", Value::Bool(enumerable));
    heap.set_prop(descriptor_id, "configurable", Value::Bool(configurable));
    Value::Object(descriptor_id)
}

fn is_iterator_prototype_object(object_id: usize, heap: &Heap) -> bool {
    match heap.intrinsic("Iterator") {
        Value::Object(iterator_constructor_id) => {
            matches!(heap.get_prop(iterator_constructor_id, "prototype"), Value::Object(iterator_prototype_id) if iterator_prototype_id == object_id)
        }
        _ => false,
    }
}

/// Defines `key` on `object_id` as an accessor when the descriptor has a
/// `get` or `set`; false for a data descriptor.
fn define_accessor_from(object_id: usize, key: &str, descriptor_id: usize, heap: &mut Heap) -> bool {
    let has_get = heap.object_has_own_property(descriptor_id, "get");
    let has_set = heap.object_has_own_property(descriptor_id, "set");
    if !has_get && !has_set {
        if heap.object_has_own_property(descriptor_id, "value") {
            heap.delete_js_accessor(object_id, key);
        }
        return false;
    }
    let get = has_get.then(|| heap.get_prop(descriptor_id, "get"));
    let set = has_set.then(|| heap.get_prop(descriptor_id, "set"));
    heap.define_js_accessor(object_id, key, get, set);
    true
}

pub fn get_own_property_descriptor(args: &[Value], heap: &mut Heap) -> Value {
    let target = match args.first() {
        Some(value) => value,
        None => return Value::Undefined,
    };
    let key = args
        .get(1)
        .map(|v| to_prop_key_with_heap(v, heap))
        .unwrap_or_default();
    match target {
        Value::Object(id) => {
            if internal::is_internal_property_name(&key) {
                return Value::Undefined;
            }
            if let Some(host) = heap.own_host_accessor(*id, &key) {
                let getter = host.get.map(|binding| heap.alloc_host_function(binding, &format!("get {key}"), 0)).unwrap_or(Value::Undefined);
                let setter = host.set.map(|binding| heap.alloc_host_function(binding, &format!("set {key}"), 1)).unwrap_or(Value::Undefined);
                return create_accessor_descriptor(getter, setter, true, true, heap);
            }
            if let Some((getter, setter)) = heap.own_js_accessor(*id, &key) {
                let attrs = heap.own_property_attrs(*id, &key).unwrap_or(0);
                return create_accessor_descriptor(
                    getter,
                    setter,
                    attrs & attr::ENUMERABLE != 0,
                    attrs & attr::CONFIGURABLE != 0,
                    heap,
                );
            }
            if is_iterator_prototype_object(*id, heap)
                && key == "Symbol.toStringTag"
                && let (Some(getter_id), Some(setter_id)) = (
                    builtins::resolve("Iterator", "prototypeToStringTagGet"),
                    builtins::resolve("Iterator", "prototypeToStringTagSet"),
                )
            {
                return create_accessor_descriptor(
                    Value::Builtin(getter_id),
                    Value::Builtin(setter_id),
                    false,
                    true,
                    heap,
                );
            }
            if !heap.object_has_own_property(*id, &key) {
                return Value::Undefined;
            }
            let value = heap.get_prop(*id, &key);
            let (writable, enumerable, configurable) = if internal::is_arguments_object(heap, *id)
                && internal::is_arguments_non_enumerable_property(&key)
            {
                (true, false, true)
            } else {
                let attrs = heap.own_property_attrs(*id, &key).unwrap_or(attr::DEFAULT);
                (attrs & attr::WRITABLE != 0, attrs & attr::ENUMERABLE != 0, attrs & attr::CONFIGURABLE != 0)
            };
            create_data_descriptor(value, writable, enumerable, configurable, heap)
        }
        Value::Array(id) => {
            if key == "length" {
                let value = heap.get_array_prop(*id, "length");
                return create_data_descriptor(value, heap.array_length_writable(*id), false, false, heap);
            }
            if !heap.array_has_own_property(*id, &key) {
                return Value::Undefined;
            }
            if let Ok(index) = key.parse::<usize>()
                && let Some((getter, setter)) = heap.array_accessor(*id, index)
            {
                let flags = heap.array_element_attrs(*id, index).unwrap_or(0);
                return create_accessor_descriptor(getter, setter, flags & attr::ENUMERABLE != 0, flags & attr::CONFIGURABLE != 0, heap);
            }
            if let Some((getter, setter)) = heap.array_named_accessor(*id, &key) {
                let flags = heap.array_named_attrs(*id, &key).unwrap_or(0);
                return create_accessor_descriptor(getter, setter, flags & attr::ENUMERABLE != 0, flags & attr::CONFIGURABLE != 0, heap);
            }
            let flags = match key.parse::<usize>() {
                Ok(index) => heap.array_element_attrs(*id, index),
                Err(_) => heap.array_named_attrs(*id, &key),
            }
            .unwrap_or(attr::DEFAULT);
            let value = heap.get_array_prop(*id, &key);
            create_data_descriptor(value, flags & attr::WRITABLE != 0, flags & attr::ENUMERABLE != 0, flags & attr::CONFIGURABLE != 0, heap)
        }
        Value::Function(index) | Value::DynamicFunction(index) => {
            let dynamic = matches!(target, Value::DynamicFunction(_));
            if key == "length" && !heap.function_prop_deleted(dynamic, *index, "length") && heap.function_object(dynamic, *index).is_none_or(|id| !heap.object_has_own_property(id, "length")) {
                let length = crate::vm::props::resolve_get_prop(target, "length", None, heap);
                return create_data_descriptor(length, false, false, true, heap);
            }
            if dynamic && key == "name" {
                heap.function_object_mut(true, *index);
            }
            if key == "prototype" {
                heap.settle_prototype(target);
            }
            match heap.function_object(dynamic, *index) {
                Some(holder) if heap.object_has_own_property(holder, &key) => {
                    if key == "name" {
                        let value = heap.get_prop(holder, "name");
                        return create_data_descriptor(value, false, false, true, heap);
                    }
                    get_own_property_descriptor(&[Value::Object(holder), Value::String(JsStr::from_carrier(&key))], heap)
                }
                _ => Value::Undefined,
            }
        }
        Value::Builtin(id) | Value::BoundBuiltin(_, id, _) if matches!(target, Value::Builtin(_)) || builtins::is_anonymous_function(*id) => {
            if heap.builtin_prop_deleted(*id, &key) {
                Value::Undefined
            } else if key == "length" {
                let len = builtins::length(*id);
                create_data_descriptor(Value::Int(len), false, false, !builtins::is_thrower(*id), heap)
            } else if key == "name" {
                let name = builtins::name(*id);
                create_data_descriptor(Value::String(JsStr::from_carrier(&name)), false, false, !builtins::is_thrower(*id), heap)
            } else {
                Value::Undefined
            }
        }
        Value::String(text) if key == "length" => create_data_descriptor(Value::Int(text.units() as i32), false, false, false, heap),
        Value::String(text) => match key.parse::<usize>().ok().and_then(|index| text.char_at(index)) {
            Some(c) => create_data_descriptor(Value::String(c), false, true, false, heap),
            None => Value::Undefined,
        },
        other => match heap.exotic_object(other) {
            Some(own) => get_own_property_descriptor(&[Value::Object(own), Value::String(JsStr::from_carrier(&key))], heap),
            None => Value::Undefined,
        },
    }
}

/// `Object.getOwnPropertySymbols(target)`: the symbol keys among the own keys.
/// Core-js detects native symbols through this function, so it must exist.
pub fn get_own_property_symbols(args: &[Value], heap: &mut Heap) -> Value {
    let symbols_array_id = heap.alloc_array();
    let holder = args.first().and_then(|target| match target {
        Value::Object(id) => Some(*id),
        Value::Function(index) => heap.function_object(false, *index),
        Value::DynamicFunction(index) => heap.function_object(true, *index),
        other => heap.exotic_object(other),
    });
    let mut keys = holder.map(|id| heap.own_keys(id)).unwrap_or_default();
    if let Some(Value::Array(id)) = args.first() {
        keys.extend(heap.array_named_keys(*id));
    }
    for key in keys {
        if let Some(symbol_id) = heap.symbol_id_for_property_key(&key) {
            heap.array_push(symbols_array_id, Value::Symbol(symbol_id));
        }
    }
    Value::Array(symbols_array_id)
}

pub fn get_own_property_names(args: &[Value], heap: &mut Heap) -> Value {
    let names_array_id = heap.alloc_array();
    let target = args.first();
    let target = match target {
        Some(value) => value,
        None => return Value::Array(names_array_id),
    };
    heap.settle_prototype(target);
    let names: Vec<String> = match target {
        Value::Object(id) => visible_object_property_names(heap, *id),
        Value::Function(function_index) => heap.function_keys(*function_index),
        Value::DynamicFunction(index) => heap.dynamic_function_keys(*index),
        Value::String(s) => {
            let mut keys: Vec<String> = (0..s.units()).map(|i| i.to_string()).collect();
            keys.push("length".to_string());
            keys
        }
        Value::Array(id) => {
            let mut keys = Vec::new();
            for index in 0..heap.array_len(*id) {
                if !heap.array_is_hole(*id, index) {
                    keys.push(index.to_string());
                }
            }
            keys.push("length".to_string());
            keys.extend(heap.array_named_keys(*id).into_iter().filter(|key| !internal::is_internal_property_name(key) && !internal::is_symbol_property_key(key) && !key.starts_with("Symbol.")));
            keys
        }
        Value::Builtin(id) | Value::BoundBuiltin(_, id, _) if matches!(target, Value::Builtin(_)) || builtins::is_anonymous_function(*id) => {
            let mut keys = Vec::new();
            if !heap.builtin_prop_deleted(*id, "length") {
                keys.push("length".to_string());
            }
            if !heap.builtin_prop_deleted(*id, "name") {
                keys.push("name".to_string());
            }
            if is_typed_array_constructor(*id) {
                keys.push("prototype".to_string());
                keys.push("BYTES_PER_ELEMENT".to_string());
            }
            keys
        }
        other => heap.exotic_object(other).map(|id| visible_object_property_names(heap, id)).unwrap_or_default(),
    };
    for name in names {
        if name.starts_with("Symbol.") && heap.symbol_id_for_property_key(&name).is_some() {
            continue;
        }
        heap.array_push(names_array_id, Value::String(JsStr::from_carrier(&name)));
    }
    Value::Array(names_array_id)
}

pub fn define_property(args: &[Value], heap: &mut Heap) -> Value {
    let target = match args.first() {
        Some(value) => value.clone(),
        None => return Value::Undefined,
    };
    let key = args
        .get(1)
        .map(|v| to_prop_key_with_heap(v, heap))
        .unwrap_or_default();
    let descriptor = args.get(2).cloned().unwrap_or(Value::Undefined);
    if let (Value::Object(id), Value::Object(descriptor_id)) = (&target, &descriptor)
        && define_accessor_from(*id, &key, *descriptor_id, heap)
    {
        return target;
    }
    let descriptor_value = match descriptor {
        Value::Object(descriptor_id) => {
            if heap.object_has_own_property(descriptor_id, "value") {
                heap.get_prop(descriptor_id, "value")
            } else {
                Value::Undefined
            }
        }
        _ => Value::Undefined,
    };
    match target {
        Value::Object(id) => {
            heap.set_prop(id, &key, descriptor_value);
        }
        Value::Array(id) => {
            heap.set_array_prop(id, &key, descriptor_value);
        }
        Value::Function(function_index) => {
            heap.set_function_prop(function_index, &key, descriptor_value);
        }
        _ => {}
    }
    target
}


/// `ValidateAndApplyPropertyDescriptor` on an ordinary object: defines or
/// changes `key`, or explains why it may not.
fn define_typed_element(object_id: usize, view: crate::runtime::heap::buffers::TypedView, index: Option<usize>, key: &str, desc: &Descriptor, heap: &mut Heap) -> Result<(), String> {
    let refused = || Err(format!("Cannot redefine property: {key}"));
    let Some(index) = index else { return refused() };
    if desc.is_accessor() || desc.configurable == Some(false) || desc.enumerable == Some(false) || desc.writable == Some(false) {
        return refused();
    }
    if let Some(value) = &desc.value {
        let bigint = matches!(view.kind, crate::runtime::heap::buffers::ElementKind::BigInt64 | crate::runtime::heap::buffers::ElementKind::BigUint64);
        if bigint != matches!(value, Value::BigInt(_)) {
            return Err("Cannot convert value to the element type".into());
        }
        heap.typed_set_value(view, index, value);
    }
    let _ = object_id;
    Ok(())
}

fn define_own_property(object_id: usize, key: &str, desc: Descriptor, heap: &mut Heap) -> Result<(), String> {
    if let Some(view) = heap.typed_view(object_id)
        && let Some(numeric) = crate::runtime::heap::buffers::numeric_key(key)
    {
        let index = heap.typed_element_index(view, numeric);
        return define_typed_element(object_id, view, index, key, &desc, heap);
    }
    let bit = |on: bool, flag: u8| if on { flag } else { 0 };
    heap.release_host_accessor(object_id, key);
    let Some(current) = heap.own_property_attrs(object_id, key) else {
        if !heap.is_extensible(object_id) {
            return Err(format!("Cannot define property {key}, object is not extensible"));
        }
        let attrs = bit(desc.enumerable == Some(true), attr::ENUMERABLE) | bit(desc.configurable == Some(true), attr::CONFIGURABLE);
        if desc.is_accessor() {
            heap.define_js_accessor(object_id, key, Some(desc.get.unwrap_or(Value::Undefined)), Some(desc.set.unwrap_or(Value::Undefined)));
            heap.set_own_property_attrs(object_id, key, attrs);
        } else {
            let attrs = attrs | bit(desc.writable == Some(true), attr::WRITABLE);
            heap.define_own_data(object_id, key, desc.value.unwrap_or(Value::Undefined), attrs);
        }
        return Ok(());
    };
    let current_accessor = heap.own_js_accessor(object_id, key);
    let refuse = || Err(format!("Cannot redefine property: {key}"));
    if current & attr::CONFIGURABLE == 0 {
        if desc.configurable == Some(true) || desc.enumerable.is_some_and(|e| e != (current & attr::ENUMERABLE != 0)) {
            return refuse();
        }
        match &current_accessor {
            Some((get, set)) => {
                if desc.is_data()
                    || desc.get.as_ref().is_some_and(|g| !crate::runtime::builtins::object::same_value(g, get))
                    || desc.set.as_ref().is_some_and(|s| !crate::runtime::builtins::object::same_value(s, set))
                {
                    return refuse();
                }
            }
            None => {
                if desc.is_accessor() {
                    return refuse();
                }
                if current & attr::WRITABLE == 0
                    && (desc.writable == Some(true)
                        || desc.value.as_ref().is_some_and(|v| !crate::runtime::builtins::object::same_value(v, &heap.get_prop(object_id, key))))
                {
                    return refuse();
                }
            }
        }
    }
    let enumerable = desc.enumerable.unwrap_or(current & attr::ENUMERABLE != 0);
    let configurable = desc.configurable.unwrap_or(current & attr::CONFIGURABLE != 0);
    let attrs = bit(enumerable, attr::ENUMERABLE) | bit(configurable, attr::CONFIGURABLE);
    if desc.is_accessor() {
        let (get, set) = match current_accessor {
            Some((get, set)) => (desc.get.unwrap_or(get), desc.set.unwrap_or(set)),
            None => (desc.get.unwrap_or(Value::Undefined), desc.set.unwrap_or(Value::Undefined)),
        };
        heap.define_js_accessor(object_id, key, Some(get), Some(set));
        heap.set_own_property_attrs(object_id, key, attrs);
    } else if desc.is_data() || current_accessor.is_none() {
        let (value, writable) = match current_accessor {
            Some(_) => (Value::Undefined, false),
            None => (heap.get_prop(object_id, key), current & attr::WRITABLE != 0),
        };
        let writable = desc.writable.unwrap_or(writable);
        let value = desc.value.unwrap_or(value);
        heap.define_own_data(object_id, key, value, attrs | bit(writable, attr::WRITABLE));
    } else {
        heap.set_own_property_attrs(object_id, key, attrs);
    }
    Ok(())
}

/// `[[DefineOwnProperty]]` on an array: `length`, an element, or a named property.
/// Errors are messages; a `RangeError: ` prefix marks the one range error.
fn define_array_property(array_id: usize, key: &str, desc: Descriptor, heap: &mut Heap) -> Result<(), String> {
    let redefine = || Err(format!("Cannot redefine property: {key}"));
    if key == "length" {
        let target = match &desc.value {
            Some(value) => {
                let number = crate::runtime::builtins::to_number(value);
                let uint = crate::runtime::heap::buffers::to_uint32(number);
                if f64::from(uint) != number {
                    return Err("RangeError: Invalid array length".into());
                }
                Some(uint as usize)
            }
            None => None,
        };
        if desc.is_accessor() || desc.configurable == Some(true) || desc.enumerable == Some(true) {
            return redefine();
        }
        let current = heap.array_len(array_id);
        let writable = heap.array_length_writable(array_id);
        if !writable && (desc.writable == Some(true) || target.is_some_and(|t| t != current)) {
            return redefine();
        }
        if let Some(requested) = target {
            let reached = heap.define_array_length(array_id, requested);
            if desc.writable == Some(false) {
                heap.set_array_length_writable(array_id, false);
            }
            if reached != requested {
                return redefine();
            }
        }
        if desc.writable == Some(false) {
            heap.set_array_length_writable(array_id, false);
        }
        return Ok(());
    }
    let bit = |on: bool, flag: u8| if on { flag } else { 0 };
    if let Ok(index) = key.parse::<usize>()
        && index < crate::runtime::heap::MAX_ARRAY_LENGTH
    {
        let current = heap.array_element_attrs(array_id, index);
        let current_accessor = heap.array_accessor(array_id, index);
        let Some(current) = current else {
            if !heap.array_extensible(array_id) || (index >= heap.array_len(array_id) && !heap.array_length_writable(array_id)) {
                return Err(format!("Cannot define property {key}, array is not extensible"));
            }
            let attrs = bit(desc.enumerable == Some(true), attr::ENUMERABLE) | bit(desc.configurable == Some(true), attr::CONFIGURABLE);
            if desc.is_accessor() {
                heap.define_array_accessor(array_id, index, desc.get.unwrap_or(Value::Undefined), desc.set.unwrap_or(Value::Undefined), attrs);
            } else {
                heap.define_array_element(array_id, index, desc.value.unwrap_or(Value::Undefined), attrs | bit(desc.writable == Some(true), attr::WRITABLE));
            }
            return Ok(());
        };
        if current & attr::CONFIGURABLE == 0 {
            if desc.configurable == Some(true) || desc.enumerable.is_some_and(|e| e != (current & attr::ENUMERABLE != 0)) {
                return redefine();
            }
            match &current_accessor {
                Some((get, set)) => {
                    let differs = |wanted: &Option<Value>, held: &Value| wanted.as_ref().is_some_and(|w| !crate::runtime::builtins::object::same_value(w, held));
                    if desc.is_data() || differs(&desc.get, get) || differs(&desc.set, set) {
                        return redefine();
                    }
                }
                None => {
                    if desc.is_accessor() {
                        return redefine();
                    }
                    if current & attr::WRITABLE == 0 {
                        if desc.writable == Some(true) {
                            return redefine();
                        }
                        if let Some(value) = &desc.value
                            && !crate::runtime::builtins::object::same_value(value, &heap.get_array_prop(array_id, key))
                        {
                            return redefine();
                        }
                    }
                }
            }
        }
        let enumerable = desc.enumerable.unwrap_or(current & attr::ENUMERABLE != 0);
        let configurable = desc.configurable.unwrap_or(current & attr::CONFIGURABLE != 0);
        let shared = bit(enumerable, attr::ENUMERABLE) | bit(configurable, attr::CONFIGURABLE);
        if desc.is_accessor() || (current_accessor.is_some() && !desc.is_data()) {
            let (get, set) = current_accessor.unwrap_or((Value::Undefined, Value::Undefined));
            heap.define_array_accessor(array_id, index, desc.get.unwrap_or(get), desc.set.unwrap_or(set), shared);
            return Ok(());
        }
        let (held, writable) = match current_accessor {
            Some(_) => (Value::Undefined, false),
            None => (heap.get_array_prop(array_id, key), current & attr::WRITABLE != 0),
        };
        let value = desc.value.unwrap_or(held);
        heap.define_array_element(array_id, index, value, shared | bit(desc.writable.unwrap_or(writable), attr::WRITABLE));
        return Ok(());
    }
    // A named property: ordinary validation against its stored attributes.
    let current = heap.array_named_attrs(array_id, key);
    match current {
        None => {
            if !heap.array_extensible(array_id) {
                return Err(format!("Cannot define property {key}, array is not extensible"));
            }
            let attrs = bit(desc.enumerable == Some(true), attr::ENUMERABLE) | bit(desc.configurable == Some(true), attr::CONFIGURABLE);
            if desc.is_accessor() {
                heap.define_array_named_accessor(array_id, key, desc.get.unwrap_or(Value::Undefined), desc.set.unwrap_or(Value::Undefined), attrs);
            } else {
                heap.define_array_named(array_id, key, desc.value.unwrap_or(Value::Undefined), attrs | bit(desc.writable == Some(true), attr::WRITABLE));
            }
        }
        Some(current) => {
            let current_accessor = heap.array_named_accessor(array_id, key);
            if current & attr::CONFIGURABLE == 0 {
                if desc.configurable == Some(true) || desc.enumerable.is_some_and(|e| e != (current & attr::ENUMERABLE != 0)) {
                    return redefine();
                }
                match &current_accessor {
                    Some((get, set)) => {
                        let differs = |wanted: &Option<Value>, held: &Value| wanted.as_ref().is_some_and(|w| !crate::runtime::builtins::object::same_value(w, held));
                        if desc.is_data() || differs(&desc.get, get) || differs(&desc.set, set) {
                            return redefine();
                        }
                    }
                    None => {
                        if desc.is_accessor() {
                            return redefine();
                        }
                        if current & attr::WRITABLE == 0 && (desc.writable == Some(true) || desc.value.as_ref().is_some_and(|v| !crate::runtime::builtins::object::same_value(v, &heap.get_array_prop(array_id, key)))) {
                            return redefine();
                        }
                    }
                }
            }
            let shared = bit(desc.enumerable.unwrap_or(current & attr::ENUMERABLE != 0), attr::ENUMERABLE) | bit(desc.configurable.unwrap_or(current & attr::CONFIGURABLE != 0), attr::CONFIGURABLE);
            if desc.is_accessor() || (current_accessor.is_some() && !desc.is_data()) {
                let (get, set) = current_accessor.unwrap_or((Value::Undefined, Value::Undefined));
                heap.define_array_named_accessor(array_id, key, desc.get.unwrap_or(get), desc.set.unwrap_or(set), shared);
            } else {
                let (held, writable) = match current_accessor {
                    Some(_) => (Value::Undefined, false),
                    None => (heap.get_array_prop(array_id, key), current & attr::WRITABLE != 0),
                };
                heap.define_array_named(array_id, key, desc.value.unwrap_or(held), shared | bit(desc.writable.unwrap_or(writable), attr::WRITABLE));
            }
        }
    }
    Ok(())
}

fn type_error(heap: &mut Heap, message: String) -> crate::runtime::builtins::BuiltinError {
    crate::runtime::builtins::BuiltinError::Throw(crate::runtime::builtins::error::type_error(&[Value::String(JsStr::from(message))], heap))
}

fn throw_message(heap: &mut Heap, message: String) -> NativeStep {
    NativeStep::Throw(crate::runtime::builtins::error::type_error(&[Value::String(JsStr::from(message))], heap))
}

pub(crate) fn apply_descriptor(target: &Value, key: &str, desc: Descriptor, heap: &mut Heap) -> Result<(), crate::runtime::builtins::BuiltinError> {
    use crate::runtime::builtins::BuiltinError;
    match target {
        Value::Object(id) => define_own_property(*id, key, desc, heap).map_err(|message| type_error(heap, message)),
        Value::Function(index) | Value::DynamicFunction(index) => {
            if key == "prototype" {
                heap.settle_prototype(target);
            }
            let holder = heap.function_object_mut(matches!(target, Value::DynamicFunction(_)), *index);
            // `length` and `name` are virtual until redefined: store them with
            // their default attributes (configurable, read-only) first.
            if (key == "length" || key == "name") && !heap.object_has_own_property(holder, key) {
                let value = crate::vm::props::resolve_get_prop(target, key, None, heap);
                heap.define_own_data(holder, key, value, attr::CONFIGURABLE);
            }
            define_own_property(holder, key, desc, heap).map_err(|message| type_error(heap, message))
        }
        Value::Array(id) => define_array_property(*id, key, desc, heap).map_err(|message| match message.strip_prefix("RangeError: ") {
            Some(text) => BuiltinError::Throw(crate::runtime::builtins::error::range_error(&[Value::String(JsStr::from(text.to_string()))], heap)),
            None => type_error(heap, message),
        }),
        Value::Map(_) | Value::Set(_) | Value::Date(_) | Value::Promise(_) | Value::Generator(_) | Value::BoundFunction(_) => {
            if let Some(own) = heap.exotic_object_mut(target) {
                define_own_property(own, key, desc, heap).map_err(|message| type_error(heap, message))?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn applied(target: &Value, key: &str, desc: Descriptor, report: bool, heap: &mut Heap) -> NativeStep {
    match apply_descriptor(target, key, desc, heap) {
        Ok(()) => NativeStep::Done(if report { Value::Bool(true) } else { target.clone() }),
        Err(_) if report => NativeStep::Done(Value::Bool(false)),
        Err(crate::runtime::builtins::BuiltinError::Throw(thrown)) => NativeStep::Throw(thrown),
        Err(_) => NativeStep::Done(Value::Undefined),
    }
}

/// `Object.defineProperty` (`report` false) or `Reflect.defineProperty` (true) once the key is known.
pub(crate) fn define_property_step(target: Value, key: String, descriptor: Value, report: bool, heap: &mut Heap) -> NativeStep {
    if !native_call::is_object(&target) {
        if matches!(target, Value::Undefined | Value::Null | Value::Bool(_) | Value::Int(_) | Value::Number(_) | Value::String(_)) {
            return throw_message(heap, "Object.defineProperty called on non-object".into());
        }
        return NativeStep::Done(define_property(&[target, Value::String(JsStr::from_carrier(&key)), descriptor], heap));
    }
    match property_descriptor::read_plain(&descriptor, heap) {
        Some(Ok(desc)) if !is_array_length_object(&target, &key, &desc) => return applied(&target, &key, desc, report, heap),
        Some(Err(message)) => return throw_message(heap, message),
        _ => {}
    }
    property_descriptor::read(descriptor, target.clone(), heap, Box::new(move |desc, heap| {
        if is_array_length_object(&target, &key, &desc) {
            return length_converted(target, key, desc, report, heap);
        }
        applied(&target, &key, desc, report, heap)
    }))
}

fn range_error_step(heap: &mut Heap, message: &str) -> NativeStep {
    NativeStep::Throw(crate::runtime::builtins::error::range_error(&[Value::String(JsStr::from(message.to_string()))], heap))
}

/// `array.length = value` for a value that is not a number: it is converted twice, as `ArraySetLength` does.
pub(crate) fn assign_length_step(target: Value, value: Value, strict: bool, heap: &mut Heap) -> NativeStep {
    let Value::Array(id) = target else { return NativeStep::Done(Value::Undefined) };
    if !heap.array_length_writable(id) {
        return if strict { throw_message(heap, "Cannot assign to read only property 'length' of object".into()) } else { NativeStep::Done(Value::Undefined) };
    }
    let state = vec![target, value.clone(), Value::Bool(strict)];
    native_call::to_primitive_with(value, native_call::Hint::Number, heap, state, |state, first, heap| {
        let again = state[1].clone();
        let mut state = state;
        state.push(first);
        native_call::to_primitive_with(again, native_call::Hint::Number, heap, state, |state, second, heap| {
            let first = state[3].clone();
            if matches!(first, Value::Symbol(_) | Value::BigInt(_)) || matches!(second, Value::Symbol(_) | Value::BigInt(_)) {
                return throw_message(heap, "Cannot convert the array length to a number".into());
            }
            let number = crate::runtime::builtins::to_number(&second);
            let uint = crate::runtime::builtins::to_number(&first);
            if crate::runtime::heap::buffers::to_uint32(uint) as f64 != number {
                return range_error_step(heap, "Invalid array length");
            }
            let strict = matches!(state[2], Value::Bool(true));
            let mut desc = Descriptor::default();
            desc.value = Some(Value::Number(number));
            match apply_descriptor(&state[0], "length", desc, heap) {
                Err(crate::runtime::builtins::BuiltinError::Throw(thrown)) if strict => NativeStep::Throw(thrown),
                _ => NativeStep::Done(Value::Undefined),
            }
        })
    })
}

fn is_array_length_object(target: &Value, key: &str, desc: &Descriptor) -> bool {
    matches!(target, Value::Array(_)) && key == "length" && desc.value.as_ref().is_some_and(native_call::is_object)
}

/// `ArraySetLength` converts the new length twice, once with `ToUint32` and once with `ToNumber`.
fn length_number(value: Value, heap: &mut Heap, then: Box<dyn FnOnce(f64, &mut Heap) -> NativeStep>) -> NativeStep {
    let again = value.clone();
    native_call::to_primitive(value, native_call::Hint::Number, heap, Box::new(move |first, heap| {
        native_call::to_primitive(again, native_call::Hint::Number, heap, Box::new(move |second, heap| {
            if matches!(first, Value::Symbol(_) | Value::BigInt(_)) || matches!(second, Value::Symbol(_) | Value::BigInt(_)) {
                return throw_message(heap, "Cannot convert the array length to a number".into());
            }
            let number = crate::runtime::builtins::to_number(&second);
            let first = crate::runtime::builtins::to_number(&first);
            if crate::runtime::heap::buffers::to_uint32(first) as f64 != number {
                return range_error_step(heap, "Invalid array length");
            }
            then(number, heap)
        }))
    }))
}

fn length_converted(target: Value, key: String, mut desc: Descriptor, report: bool, heap: &mut Heap) -> NativeStep {
    let Some(value) = desc.value.clone() else { return applied(&target, &key, desc, report, heap) };
    length_number(value, heap, Box::new(move |number, heap| {
        desc.value = Some(Value::Number(number));
        applied(&target, &key, desc, report, heap)
    }))
}

/// `Object.defineProperty(target, key, descriptor)`.
pub fn define_property_checked(args: &[Value], ctx: &mut crate::runtime::builtins::BuiltinContext) -> Result<Value, crate::runtime::builtins::BuiltinError> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    let key = args.get(1).cloned().unwrap_or(Value::Undefined);
    let descriptor = args.get(2).cloned().unwrap_or(Value::Undefined);
    let step = if native_call::is_object(&target) && native_call::is_object(&key) {
        native_call::to_property_key(key, ctx.heap, Box::new(move |key, heap| define_property_step(target, key, descriptor, false, heap)))
    } else {
        let key = to_prop_key_with_heap(&key, ctx.heap);
        define_property_step(target, key, descriptor, false, ctx.heap)
    };
    native_call::run(step, ctx.heap)
}

struct DefineAll {
    target: Value,
    props: Value,
    keys: Vec<String>,
    next: usize,
    collected: Vec<(String, Descriptor)>,
}

impl DefineAll {
    fn held(&self) -> Vec<Value> {
        let mut held = vec![self.target.clone(), self.props.clone()];
        for (_, desc) in &self.collected {
            desc.held(&mut held);
        }
        held
    }

    fn apply_all(mut self, heap: &mut Heap) -> NativeStep {
        let pending = self.collected.iter().position(|(key, desc)| is_array_length_object(&self.target, key, desc));
        if let Some(at) = pending
            && let Some(value) = self.collected[at].1.value.clone()
        {
            return length_number(value, heap, Box::new(move |number, heap| {
                self.collected[at].1.value = Some(Value::Number(number));
                self.apply_all(heap)
            }));
        }
        for (key, desc) in std::mem::take(&mut self.collected) {
            if let Err(crate::runtime::builtins::BuiltinError::Throw(thrown)) = apply_descriptor(&self.target, &key, desc, heap) {
                return NativeStep::Throw(thrown);
            }
        }
        NativeStep::Done(self.target)
    }

    fn advance(mut self, heap: &mut Heap) -> NativeStep {
        let Some(key) = self.keys.get(self.next).cloned() else { return self.apply_all(heap) };
        self.next += 1;
        let getter = heap
            .property_holder(&self.props)
            .and_then(|id| heap.accessor_getter(id, &key))
            .filter(|getter| !matches!(getter, Value::Undefined));
        if let Some(getter) = getter {
            let held = self.held();
            let this = self.props.clone();
            return NativeStep::call_held(getter, this, Vec::new(), held, Box::new(move |value, heap| self.described(key, value, heap)));
        }
        let value = crate::vm::props::resolve_get_prop(&self.props, &key, None, heap);
        self.described(key, value, heap)
    }

    fn described(self, key: String, value: Value, heap: &mut Heap) -> NativeStep {
        let mut kept = self.held();
        kept.push(value.clone());
        property_descriptor::read(value, kept, heap, Box::new(move |desc, heap| {
            let mut next = self;
            next.collected.push((key, desc));
            next.advance(heap)
        }))
    }
}

/// `Object.defineProperties(target, descriptors)` and the properties argument of `Object.create`:
/// every descriptor is read first, then each is applied.
pub(crate) fn define_properties_step(target: Value, props: Value, heap: &mut Heap) -> NativeStep {
    let keys = match &props {
        Value::Undefined | Value::Null => return throw_message(heap, "Property descriptors must be an object".into()),
        Value::Object(id) => {
            let mut keys = crate::runtime::builtins::object::visible_object_keys(heap, *id);
            if let Value::Array(symbols) = get_own_property_symbols(&[props.clone()], heap) {
                let symbols: Vec<Value> = heap.array_elements(symbols).unwrap_or(&[]).to_vec();
                for symbol in &symbols {
                    let key = to_prop_key_with_heap(symbol, heap);
                    if heap.own_property_attrs(*id, &key).is_some_and(|attrs| attrs & crate::runtime::heap::property_map::attr::ENUMERABLE != 0) {
                        keys.push(key);
                    }
                }
            }
            keys
        }
        Value::String(text) => (0..text.units()).map(|at| at.to_string()).collect(),
        // Other primitives have no own enumerable properties.
        other if !native_call::is_object(other) => return NativeStep::Done(target),
        other => crate::runtime::builtins::object::own_enumerable_entries(heap, other).into_iter().map(|(key, _)| key).collect(),
    };
    DefineAll { target, props, keys, next: 0, collected: Vec::new() }.advance(heap)
}

pub fn define_properties_checked(args: &[Value], ctx: &mut crate::runtime::builtins::BuiltinContext) -> Result<Value, crate::runtime::builtins::BuiltinError> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    if !native_call::is_object(&target) {
        return Err(type_error(ctx.heap, "Object.defineProperties called on non-object".into()));
    }
    let step = define_properties_step(target, args.get(1).cloned().unwrap_or(Value::Undefined), ctx.heap);
    native_call::run(step, ctx.heap)
}

/// `Object.getOwnPropertyDescriptors(O)`: each own string key mapped to its descriptor.
pub fn get_own_property_descriptors(
    args: &[Value],
    ctx: &mut crate::runtime::builtins::BuiltinContext,
) -> Result<Value, crate::runtime::builtins::BuiltinError> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    if matches!(target, Value::Undefined | Value::Null) {
        return Err(type_error(ctx.heap, "Object.getOwnPropertyDescriptors called on null or undefined".to_string()));
    }
    let Value::Array(names_id) = get_own_property_names(&[target.clone()], ctx.heap) else {
        return Ok(Value::Undefined);
    };
    let names: Vec<String> = ctx
        .heap
        .array_elements(names_id)
        .unwrap_or(&[])
        .iter()
        .map(|name| match name {
            Value::String(text) => text.carrier().into_owned(),
            other => other.to_string().into(),
        })
        .collect();
    let mut names = names;
    if let Value::Array(symbols_id) = get_own_property_symbols(&[target.clone()], ctx.heap) {
        let symbols: Vec<Value> = ctx.heap.array_elements(symbols_id).unwrap_or(&[]).to_vec();
        names.extend(symbols.iter().map(|symbol| to_prop_key_with_heap(symbol, ctx.heap)));
    }
    let result = ctx.heap.alloc_object();
    for name in names {
        let key = ctx.heap.property_key_value(&name);
        let descriptor = get_own_property_descriptor(&[target.clone(), key], ctx.heap);
        if !matches!(descriptor, Value::Undefined) {
            ctx.heap.set_prop(result, &name, descriptor);
        }
    }
    Ok(Value::Object(result))
}
