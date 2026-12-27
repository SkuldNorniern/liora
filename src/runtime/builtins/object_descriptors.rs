use crate::runtime::JsStr;
use crate::runtime::builtins;
use crate::runtime::builtins::internal;
use crate::runtime::heap::property_map::attr;
use crate::runtime::{Heap, Value};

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

fn is_regexp_constructor_object(object_id: usize, heap: &Heap) -> bool {
    matches!(heap.intrinsic("RegExp"), Value::Object(regexp_id) if regexp_id == object_id)
}

fn is_iterator_prototype_object(object_id: usize, heap: &Heap) -> bool {
    match heap.intrinsic("Iterator") {
        Value::Object(iterator_constructor_id) => {
            matches!(heap.get_prop(iterator_constructor_id, "prototype"), Value::Object(iterator_prototype_id) if iterator_prototype_id == object_id)
        }
        _ => false,
    }
}

fn regexp_legacy_accessor_ids(key: &str) -> Option<(u16, Option<u16>)> {
    match key {
        "$1" => builtins::resolve("RegExp", "legacy_get_paren1").map(|id| (id, None)),
        "$2" => builtins::resolve("RegExp", "legacy_get_paren2").map(|id| (id, None)),
        "$3" => builtins::resolve("RegExp", "legacy_get_paren3").map(|id| (id, None)),
        "$4" => builtins::resolve("RegExp", "legacy_get_paren4").map(|id| (id, None)),
        "$5" => builtins::resolve("RegExp", "legacy_get_paren5").map(|id| (id, None)),
        "$6" => builtins::resolve("RegExp", "legacy_get_paren6").map(|id| (id, None)),
        "$7" => builtins::resolve("RegExp", "legacy_get_paren7").map(|id| (id, None)),
        "$8" => builtins::resolve("RegExp", "legacy_get_paren8").map(|id| (id, None)),
        "$9" => builtins::resolve("RegExp", "legacy_get_paren9").map(|id| (id, None)),
        "input" | "$_" => {
            let getter_id = builtins::resolve("RegExp", "legacy_get_input")?;
            let setter_id = builtins::resolve("RegExp", "legacy_set_input")?;
            Some((getter_id, Some(setter_id)))
        }
        "lastMatch" | "$&" => {
            builtins::resolve("RegExp", "legacy_get_last_match").map(|id| (id, None))
        }
        "lastParen" | "$+" => {
            builtins::resolve("RegExp", "legacy_get_last_paren").map(|id| (id, None))
        }
        "leftContext" | "$`" => {
            builtins::resolve("RegExp", "legacy_get_left_context").map(|id| (id, None))
        }
        "rightContext" | "$'" => {
            builtins::resolve("RegExp", "legacy_get_right_context").map(|id| (id, None))
        }
        _ => None,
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
            if is_regexp_constructor_object(*id, heap)
                && heap.object_has_own_property(*id, &key)
                && let Some((getter_id, setter_id)) = regexp_legacy_accessor_ids(&key)
            {
                let getter = Value::Builtin(getter_id);
                let setter = setter_id.map(Value::Builtin).unwrap_or(Value::Undefined);
                return create_accessor_descriptor(getter, setter, false, true, heap);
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
            match heap.function_object(dynamic, *index) {
                Some(holder) if heap.object_has_own_property(holder, &key) => {
                    if key == "name" {
                        let value = heap.get_prop(holder, "name");
                        return create_data_descriptor(value, false, false, true, heap);
                    }
                    get_own_property_descriptor(&[Value::Object(holder), Value::String(JsStr::from(key))], heap)
                }
                _ => Value::Undefined,
            }
        }
        Value::Builtin(id) => {
            if heap.builtin_prop_deleted(*id, &key) {
                Value::Undefined
            } else if key == "length" {
                let len = builtins::length(*id);
                create_data_descriptor(Value::Int(len), false, false, true, heap)
            } else if key == "name" {
                let name = builtins::name(*id);
                create_data_descriptor(Value::String(JsStr::from(name.to_string())), false, false, true, heap)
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
            Some(own) => get_own_property_descriptor(&[Value::Object(own), Value::String(JsStr::from(key))], heap),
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
        other => heap.exotic_object(other),
    });
    if let Some(id) = holder {
        for key in heap.own_keys(id) {
            if let Some(symbol_id) = heap.symbol_id_for_property_key(&key) {
                heap.array_push(symbols_array_id, Value::Symbol(symbol_id));
            }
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
                keys.push(index.to_string());
            }
            keys.push("length".to_string());
            keys
        }
        Value::Builtin(id) => {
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
        heap.array_push(names_array_id, Value::String(JsStr::from(name)));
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


/// The fields a property descriptor object gives.
#[derive(Default)]
struct Descriptor {
    value: Option<Value>,
    writable: Option<bool>,
    get: Option<Value>,
    set: Option<Value>,
    enumerable: Option<bool>,
    configurable: Option<bool>,
}

impl Descriptor {
    fn read(descriptor_id: usize, heap: &Heap) -> Self {
        let field = |name: &str| heap.object_has_property(descriptor_id, name).then(|| heap.get_prop(descriptor_id, name));
        let flag = |name: &str| field(name).map(|v| crate::runtime::builtins::is_truthy(&v));
        Descriptor {
            value: field("value"),
            writable: flag("writable"),
            get: field("get"),
            set: field("set"),
            enumerable: flag("enumerable"),
            configurable: flag("configurable"),
        }
    }

    fn is_accessor(&self) -> bool {
        self.get.is_some() || self.set.is_some()
    }

    fn is_data(&self) -> bool {
        self.value.is_some() || self.writable.is_some()
    }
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

fn define_own_property(object_id: usize, key: &str, descriptor_id: usize, heap: &mut Heap) -> Result<(), String> {
    let desc = Descriptor::read(descriptor_id, heap);
    if let Some(view) = heap.typed_view(object_id)
        && let Some(numeric) = crate::runtime::heap::buffers::numeric_key(key)
    {
        let index = heap.typed_element_index(view, numeric);
        return define_typed_element(object_id, view, index, key, &desc, heap);
    }
    if desc.is_accessor() && desc.is_data() {
        return Err("Invalid property descriptor. Cannot both specify accessors and a value or writable attribute".into());
    }
    for accessor in [&desc.get, &desc.set].into_iter().flatten() {
        if !matches!(accessor, Value::Undefined) && !crate::runtime::builtins::is_callable_value(accessor, heap) {
            return Err(format!("Getter or setter must be a function: {accessor}"));
        }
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
fn define_array_property(array_id: usize, key: &str, descriptor_id: usize, heap: &mut Heap) -> Result<(), String> {
    let desc = Descriptor::read(descriptor_id, heap);
    if desc.is_accessor() && desc.is_data() {
        return Err("Invalid property descriptor. Cannot both specify accessors and a value or writable attribute".into());
    }
    let redefine = || Err(format!("Cannot redefine property: {key}"));
    if key == "length" {
        if desc.is_accessor() || desc.configurable == Some(true) || desc.enumerable == Some(true) {
            return redefine();
        }
        let current = heap.array_len(array_id);
        let writable = heap.array_length_writable(array_id);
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
        let Some(current) = current else {
            if !heap.array_extensible(array_id) || (index >= heap.array_len(array_id) && !heap.array_length_writable(array_id)) {
                return Err(format!("Cannot define property {key}, array is not extensible"));
            }
            let attrs = bit(desc.enumerable == Some(true), attr::ENUMERABLE)
                | bit(desc.configurable == Some(true), attr::CONFIGURABLE)
                | bit(desc.writable == Some(true), attr::WRITABLE);
            let value = desc.value.unwrap_or(Value::Undefined);
            heap.define_array_element(array_id, index, value, attrs);
            return Ok(());
        };
        if current & attr::CONFIGURABLE == 0 {
            if desc.configurable == Some(true) || desc.enumerable.is_some_and(|e| e != (current & attr::ENUMERABLE != 0)) || desc.is_accessor() {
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
        let value = match desc.value {
            Some(value) => value,
            None => heap.get_array_prop(array_id, key),
        };
        let attrs = bit(desc.enumerable.unwrap_or(current & attr::ENUMERABLE != 0), attr::ENUMERABLE)
            | bit(desc.configurable.unwrap_or(current & attr::CONFIGURABLE != 0), attr::CONFIGURABLE)
            | bit(desc.writable.unwrap_or(current & attr::WRITABLE != 0), attr::WRITABLE);
        heap.define_array_element(array_id, index, value, attrs);
        return Ok(());
    }
    // A named property: ordinary validation against its stored attributes.
    let current = heap.array_named_attrs(array_id, key);
    match current {
        None => {
            if !heap.array_extensible(array_id) {
                return Err(format!("Cannot define property {key}, array is not extensible"));
            }
            let attrs = bit(desc.enumerable == Some(true), attr::ENUMERABLE)
                | bit(desc.configurable == Some(true), attr::CONFIGURABLE)
                | bit(desc.writable == Some(true), attr::WRITABLE);
            heap.define_array_named(array_id, key, desc.value.unwrap_or(Value::Undefined), attrs);
        }
        Some(current) => {
            if current & attr::CONFIGURABLE == 0 {
                if desc.configurable == Some(true) || desc.enumerable.is_some_and(|e| e != (current & attr::ENUMERABLE != 0)) {
                    return redefine();
                }
                if current & attr::WRITABLE == 0 && (desc.writable == Some(true) || desc.value.as_ref().is_some_and(|v| !crate::runtime::builtins::object::same_value(v, &heap.get_array_prop(array_id, key)))) {
                    return redefine();
                }
            }
            let value = desc.value.clone().unwrap_or_else(|| heap.get_array_prop(array_id, key));
            let attrs = bit(desc.enumerable.unwrap_or(current & attr::ENUMERABLE != 0), attr::ENUMERABLE)
                | bit(desc.configurable.unwrap_or(current & attr::CONFIGURABLE != 0), attr::CONFIGURABLE)
                | bit(desc.writable.unwrap_or(current & attr::WRITABLE != 0), attr::WRITABLE);
            heap.define_array_named(array_id, key, value, attrs);
        }
    }
    Ok(())
}

fn type_error(heap: &mut Heap, message: String) -> crate::runtime::builtins::BuiltinError {
    crate::runtime::builtins::BuiltinError::Throw(crate::runtime::builtins::error::type_error(&[Value::String(JsStr::from(message))], heap))
}

/// `Object.defineProperty(target, key, descriptor)`.
pub fn define_property_checked(args: &[Value], ctx: &mut crate::runtime::builtins::BuiltinContext) -> Result<Value, crate::runtime::builtins::BuiltinError> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    let descriptor = args.get(2).cloned().unwrap_or(Value::Undefined);
    let descriptor_id = match descriptor {
        Value::Object(id) => id,
        Value::Function(index) => ctx.heap.function_object_mut(false, index),
        Value::DynamicFunction(index) => ctx.heap.function_object_mut(true, index),
        _ => return Err(type_error(ctx.heap, "Property description must be an object".into())),
    };
    match target {
        Value::Object(id) => {
            let key = args.get(1).map(|v| to_prop_key_with_heap(v, ctx.heap)).unwrap_or_default();
            define_own_property(id, &key, descriptor_id, ctx.heap).map_err(|message| type_error(ctx.heap, message))?;
            Ok(target)
        }
        Value::Function(index) | Value::DynamicFunction(index) => {
            let holder = ctx.heap.function_object_mut(matches!(target, Value::DynamicFunction(_)), index);
            let key = args.get(1).map(|v| to_prop_key_with_heap(v, ctx.heap)).unwrap_or_default();
            // `length` and `name` are virtual until redefined: store them with
            // their default attributes (configurable, read-only) first.
            if (key == "length" || key == "name") && !ctx.heap.object_has_own_property(holder, &key) {
                let value = crate::vm::props::resolve_get_prop(&target, &key, None, ctx.heap);
                ctx.heap.define_own_data(holder, &key, value, attr::CONFIGURABLE);
            }
            define_own_property(holder, &key, descriptor_id, ctx.heap).map_err(|message| type_error(ctx.heap, message))?;
            Ok(target)
        }
        Value::Array(id) => {
            let key = args.get(1).map(|v| to_prop_key_with_heap(v, ctx.heap)).unwrap_or_default();
            define_array_property(id, &key, descriptor_id, ctx.heap).map_err(|message| match message.strip_prefix("RangeError: ") {
                Some(text) => crate::runtime::builtins::BuiltinError::Throw(crate::runtime::builtins::error::range_error(&[Value::String(JsStr::from(text.to_string()))], ctx.heap)),
                None => type_error(ctx.heap, message),
            })?;
            Ok(target)
        }
        Value::Map(_) | Value::Set(_) | Value::Date(_) | Value::Promise(_) | Value::Generator(_) | Value::BoundFunction(_) => {
            let key = args.get(1).map(|v| to_prop_key_with_heap(v, ctx.heap)).unwrap_or_default();
            if let Some(own) = ctx.heap.exotic_object_mut(&target) {
                define_own_property(own, &key, descriptor_id, ctx.heap).map_err(|message| type_error(ctx.heap, message))?;
            }
            Ok(target)
        }
        Value::Undefined | Value::Null | Value::Bool(_) | Value::Int(_) | Value::Number(_) | Value::String(_) => {
            Err(type_error(ctx.heap, "Object.defineProperty called on non-object".into()))
        }
        _ => Ok(define_property(args, ctx.heap)),
    }
}

/// `Object.defineProperties(target, descriptors)`: every descriptor is read
/// first, then each is applied.
pub fn define_properties_checked(args: &[Value], ctx: &mut crate::runtime::builtins::BuiltinContext) -> Result<Value, crate::runtime::builtins::BuiltinError> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    let props_id = match args.get(1) {
        Some(Value::Object(id)) => *id,
        Some(Value::Undefined | Value::Null) | None => {
            return Err(type_error(ctx.heap, "Property descriptors must be an object".into()));
        }
        // Other primitives have no own enumerable properties.
        Some(_) => return Ok(target),
    };
    let keys = ctx.heap.object_keys(props_id);
    let descriptors: Vec<(String, Value)> = keys.into_iter().map(|key| {
        let descriptor = ctx.heap.get_prop(props_id, &key);
        (key, descriptor)
    }).collect();
    for (key, descriptor) in descriptors {
        define_property_checked(&[target.clone(), Value::String(JsStr::from(key)), descriptor], ctx)?;
    }
    Ok(target)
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
            Value::String(text) => text.to_string(),
            other => other.to_string().into(),
        })
        .collect();
    let result = ctx.heap.alloc_object();
    for name in names {
        let descriptor = get_own_property_descriptor(&[target.clone(), Value::String(JsStr::from(name.clone()))], ctx.heap);
        if !matches!(descriptor, Value::Undefined) {
            ctx.heap.set_prop(result, &name, descriptor);
        }
    }
    Ok(Value::Object(result))
}
