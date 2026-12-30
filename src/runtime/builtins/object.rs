use crate::runtime::JsStr;
use super::to_prop_key_with_heap;
use crate::runtime::builtins::{self, BuiltinContext, BuiltinError};
use crate::runtime::builtins::internal;
use crate::runtime::{Heap, Value};

#[path = "object_descriptors.rs"]
pub(crate) mod object_descriptors;

pub(super) fn visible_object_keys(heap: &Heap, object_id: usize) -> Vec<String> {
    heap.object_keys(object_id)
        .into_iter()
        .filter(|key| !internal::should_hide_from_object_keys(heap, object_id, key) && !(key.starts_with("Symbol.") && heap.symbol_id_for_property_key(key).is_some()))
        .collect()
}


/// The own enumerable `(key, value)` pairs of a value: an object's visible
/// keys, an array's present indices (holes are skipped), or a string's
/// UTF-16 code units.
pub(super) fn own_enumerable_entries(heap: &Heap, value: &Value) -> Vec<(String, Value)> {
    match value {
        Value::Object(obj_id) => visible_object_keys(heap, *obj_id)
            .into_iter()
            .map(|key| {
                let value = heap.get_prop(*obj_id, &key);
                (key, value)
            })
            .collect(),
        Value::Array(id) => {
            let elements = heap.array_elements(*id).unwrap_or(&[]);
            let indexed = (0..elements.len())
                .filter(|&index| !heap.array_is_hole(*id, index) && heap.array_element_enumerable(*id, index))
                .map(|index| (index.to_string(), elements[index].clone()));
            // Expando keys (`arr.x = 1`) follow the indices, in insertion order.
            let expandos = heap.array_own_properties(*id).into_iter();
            indexed.chain(expandos).collect()
        }
        Value::String(text) => text
            .to_units()
            .into_iter()
            .enumerate()
            .map(|(index, unit)| (index.to_string(), Value::String(JsStr::from_unit(unit))))
            .collect(),
        // A function's own enumerable properties (`length` and `name` are not).
        Value::Function(index) => heap
            .function_object(false, *index)
            .map(|id| own_enumerable_entries(heap, &Value::Object(id)))
            .unwrap_or_default(),
        Value::DynamicFunction(index) => heap
            .function_object(true, *index)
            .map(|id| own_enumerable_entries(heap, &Value::Object(id)))
            .unwrap_or_default(),
        other => heap
            .exotic_object(other)
            .map(|id| own_enumerable_entries(heap, &Value::Object(id)))
            .unwrap_or_default(),
    }
}
pub(super) fn visible_object_property_names(heap: &Heap, object_id: usize) -> Vec<String> {
    heap.object_property_names(object_id)
        .into_iter()
        .filter(|key| !internal::is_internal_property_name(key) && !internal::is_symbol_property_key(key))
        .collect()
}
pub(super) fn has_own_property_for_target(target: Option<&Value>, key: &str, heap: &Heap) -> bool {
    match target {
        Some(Value::Object(id)) => heap.object_has_own_property(*id, key),
        Some(Value::Array(id)) => heap.array_has_own_property(*id, key),
        Some(Value::DynamicFunction(index)) => {
            ((key == "name" || key == "length") && !heap.function_prop_deleted(true, *index, key))
                || heap.function_object(true, *index).is_some_and(|id| heap.object_has_own_property(id, key))
        }
        Some(Value::Function(function_index)) => {
            ((key == "name" || key == "length") && !heap.function_prop_deleted(false, *function_index, key)) || heap.function_has_own_property(*function_index, key)
        }
        Some(Value::BoundBuiltin(_, id, _)) if builtins::is_anonymous_function(*id) => (key == "length" || key == "name") && !heap.builtin_prop_deleted(*id, key),
        Some(Value::Builtin(id)) => {
            ((key == "length" || key == "name") && !heap.builtin_prop_deleted(*id, key))
                || (is_typed_array_constructor(*id)
                    && (key == "prototype" || key == "BYTES_PER_ELEMENT"))
        }
        Some(other) => heap.exotic_has_own(other, key),
        None => false,
    }
}

fn object_own_property_is_enumerable(object_id: usize, key: &str, heap: &Heap) -> bool {
    if !heap.object_has_own_property(object_id, key) {
        return false;
    }
    if internal::is_arguments_object(heap, object_id)
        && internal::is_arguments_non_enumerable_property(key)
    {
        return false;
    }
    heap.own_property_attrs(object_id, key)
        .is_some_and(|attrs| attrs & crate::runtime::heap::property_map::attr::ENUMERABLE != 0)
}

pub fn require_object_coercible(
    args: &[Value],
    ctx: &mut builtins::BuiltinContext<'_>,
) -> Result<Value, builtins::BuiltinError> {
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    if matches!(value, Value::Undefined | Value::Null) {
        return Err(builtins::BuiltinError::Throw(super::error::type_error(
            &[Value::String(
                JsStr::from("Cannot convert undefined or null to object".to_string(),
            ))],
            ctx.heap,
        )));
    }
    Ok(value)
}

/// `Object(value)` / `new Object(value)`: objects are returned as they are,
/// primitives are wrapped, and `undefined` or `null` give a new object.
pub fn to_object(args: &[Value], heap: &mut Heap) -> Value {
    match args.first() {
        None | Some(Value::Undefined) | Some(Value::Null) => {
            let prototype = match heap.intrinsic("Object") {
                Value::Object(ctor) => match heap.get_prop(ctor, "prototype") {
                    Value::Object(proto) => Some(proto),
                    _ => None,
                },
                _ => None,
            };
            Value::Object(heap.alloc_object_with_prototype(prototype))
        }
        Some(
            primitive @ (Value::String(_) | Value::Number(_) | Value::Int(_) | Value::Bool(_) | Value::Symbol(_) | Value::BigInt(_)),
        ) => Value::Object(heap.wrap_primitive(primitive.clone())),
        Some(object) => object.clone(),
    }
}

pub fn keys(args: &[Value], heap: &mut Heap) -> Value {
    let arr_id = heap.alloc_array();
    let keys: Vec<String> = match args.first() {
        Some(value @ (Value::Object(_) | Value::Array(_) | Value::String(_))) => {
            own_enumerable_entries(heap, value).into_iter().map(|(key, _)| key).collect()
        }
        // A function's `length` and `name` are not enumerable.
        Some(Value::Function(index)) => heap.function_object(false, *index).map(|id| visible_object_keys(heap, id)).unwrap_or_default(),
        Some(Value::DynamicFunction(index)) => heap.function_object(true, *index).map(|id| visible_object_keys(heap, id)).unwrap_or_default(),
        Some(other) => heap.exotic_object(other).map(|id| visible_object_keys(heap, id)).unwrap_or_default(),
        None => Vec::new(),
    };
    for key in keys {
        heap.array_push(arr_id, Value::String(JsStr::from_carrier(&key)));
    }
    Value::Array(arr_id)
}

/// `Object.values` and `Object.entries`. An object's own enumerable keys are
/// read in order with Get, so getters run; each key is checked for
/// enumerability when it is reached. Other values use their own elements.
fn values_or_entries(args: &[Value], ctx: &mut super::BuiltinContext, entries: bool) -> Result<Value, super::BuiltinError> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    if let Value::Object(id) = target {
        let keys = std::rc::Rc::new(visible_object_keys(ctx.heap, id));
        let step = gather_step(Box::new(Gather { keys, target, index: 0, out: Vec::new(), entries, key: String::new() }), ctx.heap);
        return super::native_call::run(step, ctx.heap);
    }
    let arr_id = ctx.heap.alloc_array();
    if !matches!(target, Value::Undefined | Value::Null) {
        for (key, value) in own_enumerable_entries(ctx.heap, &target) {
            let item = if entries { entry_pair(ctx.heap, key, value) } else { value };
            ctx.heap.array_push(arr_id, item);
        }
    }
    Ok(Value::Array(arr_id))
}

fn entry_pair(heap: &mut Heap, key: String, value: Value) -> Value {
    let pair_id = heap.alloc_array();
    heap.array_push(pair_id, Value::String(JsStr::from_carrier(&key)));
    heap.array_push(pair_id, value);
    Value::Array(pair_id)
}

/// `Object.values` and `Object.entries` on their way: a getter's call is waited for here.
struct Gather {
    keys: std::rc::Rc<Vec<String>>,
    target: Value,
    index: usize,
    out: Vec<Value>,
    entries: bool,
    /// The key whose getter is running.
    key: String,
}

impl super::native_call::Turns for Gather {
    fn turn(mut self: Box<Self>, value: Value, heap: &mut Heap) -> super::native_call::NativeStep {
        let key = std::mem::take(&mut self.key);
        let item = if self.entries { entry_pair(heap, key, value) } else { value };
        self.out.push(item);
        gather_step(self, heap)
    }

    fn held(&self, out: &mut Vec<Value>) -> bool {
        out.push(self.target.clone());
        out.extend(self.out.iter().cloned());
        true
    }
}

/// Continues the gather: returns a call for each accessor's getter, resuming after it, and the
/// finished array once every key is read.
fn gather_step(mut gather: Box<Gather>, heap: &mut Heap) -> super::native_call::NativeStep {
    use super::native_call::NativeStep;
    let Value::Object(id) = gather.target else {
        return NativeStep::Done(Value::Array(heap.alloc_array()));
    };
    while gather.index < gather.keys.len() {
        let key = gather.keys[gather.index].clone();
        gather.index += 1;
        if !object_own_property_is_enumerable(id, &key, heap) {
            continue;
        }
        if let Some((getter, _)) = heap.own_js_accessor(id, &key) {
            if matches!(getter, Value::Undefined) {
                let item = if gather.entries { entry_pair(heap, key, Value::Undefined) } else { Value::Undefined };
                gather.out.push(item);
                continue;
            }
            gather.key = key;
            let this_arg = gather.target.clone();
            return NativeStep::Repeat { callee: getter, this_arg, args: Vec::new(), then: gather };
        }
        let value = heap.get_prop(id, &key);
        let item = if gather.entries { entry_pair(heap, key, value) } else { value };
        gather.out.push(item);
    }
    let arr_id = heap.alloc_array();
    for item in gather.out {
        heap.array_push(arr_id, item);
    }
    NativeStep::Done(Value::Array(arr_id))
}

pub fn values(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    values_or_entries(args, ctx, false)
}

pub fn entries(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    values_or_entries(args, ctx, true)
}

/// `Object.assign`: copies each own enumerable key of each source, reading it
/// with Get (so getters run) and writing it with Set on the target.
/// What `[[Set]]` with a throwing `Set` did to a target.
enum Stored {
    Done,
    Refused(String),
    Setter(Value, Value),
}

/// `Set(target, key, value, true)` on an object-like target: a plain object, an array, a function,
/// or an exotic holder.
fn strict_store(target: &Value, key: &str, value: Value, heap: &mut Heap) -> Stored {
    use crate::runtime::heap::property_map::attr;
    let refused = |what: &str| Stored::Refused(format!("Cannot assign to {what} property '{key}'"));
    match target {
        Value::Object(id) => {
            match heap.data_attrs(*id, key) {
                Some(attrs) if attrs & attr::WRITABLE == 0 => return refused("read only"),
                Some(_) => {}
                None => {
                    if heap.may_have_accessor_named(key)
                        && let Some((_, setter)) = heap.js_accessor(*id, key)
                    {
                        return if matches!(setter, Value::Undefined) { Stored::Refused(format!("Cannot set property {key} which has only a getter")) } else { Stored::Setter(setter, value) };
                    }
                    if !heap.is_extensible(*id) && !heap.object_has_own_property(*id, key) {
                        return Stored::Refused(format!("Cannot add property {key}, object is not extensible"));
                    }
                }
            }
            heap.set_prop(*id, key, value);
        }
        Value::Array(id) => {
            let attrs = match key.parse::<usize>() {
                Ok(index) => heap.array_element_attrs(*id, index),
                Err(_) if key == "length" => (!heap.array_length_writable(*id)).then_some(0),
                Err(_) => heap.array_named_attrs(*id, key),
            };
            match attrs {
                Some(attrs) if attrs & attr::WRITABLE == 0 => return refused("read only"),
                None if key != "length" && !heap.array_has_own_property(*id, key) && !heap.array_extensible(*id) => {
                    return Stored::Refused(format!("Cannot add property {key}, object is not extensible"));
                }
                _ => {}
            }
            heap.set_array_prop(*id, key, value);
        }
        Value::Function(index) => heap.set_function_prop(*index, key, value),
        Value::DynamicFunction(index) => heap.set_dynamic_function_prop(*index, key, value),
        other => heap.set_exotic_prop(other, key, value),
    }
    Stored::Done
}

/// `Object.assign(target, ...sources)`. A source's own enumerable keys are
/// copied; an object source's getters run. Arrays, functions and strings as
/// sources copy their entries, and arrays and functions can be targets.
pub fn assign(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    let target = match args.first() {
        Some(v) => v.clone(),
        None => return Ok(Value::Undefined),
    };
    let target = match target {
        Value::Undefined | Value::Null => {
            return Err(super::BuiltinError::Throw(super::error::type_error(
                &[Value::String(JsStr::from("Cannot convert undefined or null to object".to_string()))],
                ctx.heap,
            )));
        }
        primitive @ (Value::String(_) | Value::Number(_) | Value::Int(_) | Value::Bool(_) | Value::Symbol(_) | Value::BigInt(_)) => to_object(&[primitive], ctx.heap),
        object => object,
    };
    if !matches!(target, Value::Object(_) | Value::Array(_) | Value::Function(_) | Value::DynamicFunction(_)) && ctx.heap.exotic_object_mut(&target).is_none() {
        return Ok(target);
    }
    let mut pairs: Vec<(Value, String, Option<Value>)> = Vec::new();
    for source in args.iter().skip(1) {
        let from = pairs.len();
        collect_pairs(source, &[], ctx.heap, &mut pairs);
        if pairs[from..].iter().any(|(_, key, _)| internal::is_symbol_property_key(key)) {
            pairs[from..].sort_by_key(|(_, key, _)| internal::is_symbol_property_key(key));
        }
    }
    let step = assign_step(Box::new(Assign { target, pairs: std::rc::Rc::new(pairs), index: 0, key: String::new(), reading: true, define: false }), ctx.heap);
    super::native_call::run(step, ctx.heap)
}

fn collect_pairs(source: &Value, excluded: &[String], heap: &mut Heap, pairs: &mut Vec<(Value, String, Option<Value>)>) {
    match source {
        Value::Object(src_id) => {
            for key in heap.object_keys(*src_id) {
                if !excluded.contains(&key) {
                    pairs.push((source.clone(), key, None));
                }
            }
        }
        Value::Undefined | Value::Null => {}
        other => {
            for (key, value) in own_enumerable_entries(heap, other) {
                if !excluded.contains(&key) {
                    pairs.push((other.clone(), key, Some(value)));
                }
            }
        }
    }
}

/// `CopyDataProperties(target, source, excluded)` for the object spread and the rest of an object
/// pattern: `(target, source, ...excluded)`. The properties become data properties of `target`.
pub fn copy_data(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    if let (Value::Object(target), Some(Value::Object(source))) = (&target, args.get(1))
        && ctx.heap.copy_plain(*target, *source, args.get(2..).unwrap_or(&[]))
    {
        return Ok(Value::Object(*target));
    }
    let excluded: Vec<String> = args.iter().skip(2).map(|key| to_prop_key_with_heap(key, ctx.heap)).collect();
    let mut pairs = Vec::new();
    if let Some(source) = args.get(1) {
        collect_pairs(source, &excluded, ctx.heap, &mut pairs);
    }
    let step = assign_step(Box::new(Assign { target, pairs: std::rc::Rc::new(pairs), index: 0, key: String::new(), reading: true, define: true }), ctx.heap);
    super::native_call::run(step, ctx.heap)
}

/// `Object.assign` on its way: a getter's call or a setter's call is waited for here.
struct Assign {
    target: Value,
    pairs: std::rc::Rc<Vec<(Value, String, Option<Value>)>>,
    index: usize,
    /// The key whose getter is running.
    key: String,
    /// Whether the call waited for is a getter (else a setter).
    reading: bool,
    /// Creates data properties on the target instead of setting them.
    define: bool,
}

impl super::native_call::Turns for Assign {
    fn turn(mut self: Box<Self>, value: Value, heap: &mut Heap) -> super::native_call::NativeStep {
        if !self.reading {
            return assign_step(self, heap);
        }
        let key = std::mem::take(&mut self.key);
        self.stored(&key, value, heap)
    }

    fn held(&self, out: &mut Vec<Value>) -> bool {
        out.push(self.target.clone());
        for (source, _, read) in self.pairs.iter() {
            out.push(source.clone());
            out.extend(read.iter().cloned());
        }
        true
    }
}

impl Assign {
    /// Writes `value` to the target, or asks for the call of the setter that does.
    fn stored(mut self: Box<Self>, key: &str, value: Value, heap: &mut Heap) -> super::native_call::NativeStep {
        use super::native_call::NativeStep;
        match store(&self, key, value, heap) {
            Stored::Done => assign_step(self, heap),
            Stored::Refused(message) => NativeStep::Throw(super::error::type_error(&[Value::String(JsStr::from(message))], heap)),
            Stored::Setter(setter, value) => {
                self.reading = false;
                let receiver = self.target.clone();
                NativeStep::Repeat { callee: setter, this_arg: receiver, args: vec![value], then: self }
            }
        }
    }
}

fn store(walk: &Assign, key: &str, value: Value, heap: &mut Heap) -> Stored {
    match (&walk.target, walk.define) {
        (Value::Object(id), true) => {
            heap.define_own_data(*id, key, value, crate::runtime::heap::property_map::attr::DEFAULT);
            Stored::Done
        }
        _ => strict_store(&walk.target, key, value, heap),
    }
}

fn assign_step(mut walk: Box<Assign>, heap: &mut Heap) -> super::native_call::NativeStep {
    use super::native_call::NativeStep;
    while walk.index < walk.pairs.len() {
        let pairs = walk.pairs.clone();
        let (src, key, pre_read) = &pairs[walk.index];
        walk.index += 1;
        let value = match pre_read {
            Some(value) => value.clone(),
            None => {
                let Value::Object(src_id) = src else { continue };
                let src_id = *src_id;
                if let Some(getter) = heap.accessor_getter(src_id, key).filter(|g| !matches!(g, Value::Undefined)) {
                    walk.key = key.clone();
                    walk.reading = true;
                    return NativeStep::Repeat { callee: getter, this_arg: Value::Object(src_id), args: Vec::new(), then: walk };
                }
                heap.get_prop(src_id, key)
            }
        };
        match store(&walk, key, value, heap) {
            Stored::Done => {}
            Stored::Refused(message) => return NativeStep::Throw(super::error::type_error(&[Value::String(JsStr::from(message))], heap)),
            Stored::Setter(setter, value) => {
                walk.reading = false;
                let receiver = walk.target.clone();
                return NativeStep::Repeat { callee: setter, this_arg: receiver, args: vec![value], then: walk };
            }
        }
    }
    NativeStep::Done(walk.target)
}

pub fn has_own_property(args: &[Value], heap: &mut Heap) -> Value {
    let key = args
        .get(1)
        .map(|v| to_prop_key_with_heap(v, heap))
        .unwrap_or_default();
    if internal::is_internal_property_name(&key) {
        return Value::Bool(false);
    }
    if key == "prototype" && let Some(target) = args.first() {
        heap.settle_prototype(target);
    }
    let result = has_own_property_for_target(args.first(), &key, heap);
    Value::Bool(result)
}

pub fn prevent_extensions(args: &[Value], heap: &mut Heap) -> Value {
    match args.first() {
        Some(Value::Object(id)) => heap.prevent_extensions(*id),
        Some(Value::Array(id)) => heap.array_prevent_extensions(*id),
        Some(function @ (Value::Function(_) | Value::DynamicFunction(_))) => close_function(function, None, heap),
        Some(value @ (Value::Date(_) | Value::Promise(_) | Value::Map(_) | Value::Set(_))) => {
            if let Some(holder) = heap.exotic_object_mut(value) {
                heap.prevent_extensions(holder);
            }
        }
        _ => {}
    }
    args.first().cloned().unwrap_or(Value::Undefined)
}

pub fn seal(args: &[Value], heap: &mut Heap) -> Value {
    match args.first() {
        Some(Value::Object(id)) => heap.seal_object(*id, false),
        Some(Value::Array(id)) => heap.array_seal(*id, false),
        Some(function @ (Value::Function(_) | Value::DynamicFunction(_))) => close_function(function, Some(false), heap),
        Some(value @ (Value::Date(_) | Value::Promise(_) | Value::Map(_) | Value::Set(_))) => {
            if let Some(holder) = heap.exotic_object_mut(value) {
                heap.seal_object(holder, false);
            }
        }
        _ => {}
    }
    args.first().cloned().unwrap_or(Value::Undefined)
}

/// Whether `target` may take `proto` as its prototype: not when it is closed, it is
/// `Object.prototype`, or the chain would loop.
pub(crate) fn prototype_change_allowed(target: &Value, proto: Option<usize>, heap: &mut Heap) -> bool {
    let Some(chain) = heap.chain_object(target) else { return true };
    if heap.get_proto(chain) == proto {
        return true;
    }
    let extensible = match target {
        Value::Object(id) => heap.is_extensible(*id),
        Value::Array(id) => heap.array_extensible(*id),
        _ => true,
    };
    if !extensible || heap.object_prototype_id() == Some(chain) {
        return false;
    }
    let mut ancestor = proto;
    while let Some(next) = ancestor {
        if next == chain {
            return false;
        }
        if heap.is_proxy_object(next) {
            break;
        }
        ancestor = heap.get_proto(next);
    }
    true
}

pub fn set_prototype_of(args: &[Value], heap: &mut Heap) -> Value {
    let proto = match args.get(1) {
        Some(Value::Null) => None,
        Some(value @ (Value::Builtin(_) | Value::BoundBuiltin(..))) => function_prototype_value(value, heap).as_object_id().or_else(|| heap.chain_object(value)),
        Some(value) => match heap.chain_object(value) {
            Some(id) => Some(id),
            None => return Value::Bool(false),
        },
        None => return Value::Bool(false),
    };
    let Some(target) = args.first() else { return Value::Bool(false) };
    if !prototype_change_allowed(target, proto, heap) {
        return Value::Bool(false);
    }
    if let Some(holder) = heap.function_holder(target) {
        // A function's prototype is kept on its property holder: a class's
        // parent supplies its static members.
        heap.set_prototype(holder, proto);
        return target.clone();
    }
    let chain = match (target, proto) {
        (Value::Object(id), _) => *id,
        (value, Some(proto)) if heap.set_exotic_prototype(value, proto) => return value.clone(),
        _ => return Value::Bool(false),
    };
    heap.set_prototype(chain, proto);
    target.clone()
}

/// `Object.setPrototypeOf` on a target that is no proxy.
pub fn set_prototype_of_checked(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    let proto = args.get(1).cloned().unwrap_or(Value::Undefined);
    if !matches!(proto, Value::Null) && !super::native_call::is_object(&proto) {
        let message = Value::String(JsStr::from("Object prototype may only be an Object or null".to_string()));
        return Err(super::BuiltinError::Throw(super::error::type_error(&[message], ctx.heap)));
    }
    if !super::native_call::is_object(&target) {
        return Ok(target);
    }
    match set_prototype_of(args, ctx.heap) {
        Value::Bool(false) => {
            let message = Value::String(JsStr::from("Cannot set the prototype of this object".to_string()));
            Err(super::BuiltinError::Throw(super::error::type_error(&[message], ctx.heap)))
        }
        done => Ok(done),
    }
}

pub fn property_is_enumerable(args: &[Value], heap: &mut Heap) -> Value {
    let key = args
        .get(1)
        .map(|v| to_prop_key_with_heap(v, heap))
        .unwrap_or_default();
    if internal::is_internal_property_name(&key) {
        return Value::Bool(false);
    }
    let result = match args.first() {
        Some(Value::Object(id)) => object_own_property_is_enumerable(*id, &key, heap),
        Some(Value::Array(id)) => key != "length" && heap.array_has_own_property(*id, &key) && heap.array_key_enumerable(*id, &key),
        Some(Value::Function(index)) => {
            key != "name" && heap.function_has_own_property(*index, &key) && heap.function_object(false, *index).is_some_and(|id| object_own_property_is_enumerable(id, &key, heap))
        }
        Some(Value::DynamicFunction(index)) => heap.function_object(true, *index).is_some_and(|id| object_own_property_is_enumerable(id, &key, heap)),
        Some(other) => heap.exotic_object(other).is_some_and(|id| object_own_property_is_enumerable(id, &key, heap)),
        None => false,
    };
    Value::Bool(result)
}

pub fn get_prototype_of(args: &[Value], heap: &mut Heap) -> Value {
    if let Some(value) = args.first() {
        heap.settle_generator_prototype(value);
    }
    if let Some(proto_id) = args.first().and_then(|value| heap.exotic_prototype(value)) {
        return holder_value(heap, proto_id);
    }
    match args.first() {
        Some(Value::Object(id)) => match heap.get_proto(*id) {
            Some(proto_id) => holder_value(heap, proto_id),
            None => Value::Null,
        },
        Some(Value::Array(_)) => heap.array_prototype_value(),
        Some(Value::String(_) | Value::Number(_) | Value::Int(_) | Value::Bool(_) | Value::Symbol(_) | Value::BigInt(_)) => proto_get(args, heap),
        // A function's prototype is kept on its property holder, which starts
        // out inheriting from `Function.prototype`; a class's parent is there.
        Some(Value::Function(index)) => function_holder_prototype(heap, false, *index),
        Some(Value::DynamicFunction(index)) => function_holder_prototype(heap, true, *index),
        Some(Value::BoundFunction(bound)) => match heap.get_proto(bound.object) {
            Some(id) => holder_value(heap, id),
            None => Value::Null,
        },
        Some(function @ Value::BoundBuiltin(_, _, _)) => function_prototype_value(function, heap),
        // Maps and Sets are values without an object of their own: their
        // prototype is their constructor's.
        Some(Value::Map(id)) => collection_prototype(heap, if heap.map_table(*id).is_some_and(|t| t.weak) { "WeakMap" } else { "Map" }),
        Some(Value::Set(id)) => collection_prototype(heap, if heap.set_table(*id).is_some_and(|t| t.weak) { "WeakSet" } else { "Set" }),
        Some(Value::Builtin(id)) if is_typed_array_constructor(*id) => {
            let typed_array_ctor = heap.typed_array_constructor_value();
            if typed_array_ctor == Value::Undefined {
                Value::Null
            } else {
                typed_array_ctor
            }
        }
        Some(function @ Value::Builtin(_)) => function_prototype_value(function, heap),
        Some(Value::Promise(_)) => collection_prototype(heap, "Promise"),
        Some(Value::Date(_)) => collection_prototype(heap, "Date"),
        _ => Value::Null,
    }
}

/// `Function.prototype`, the default `[[Prototype]]` of every function.
fn function_prototype_value(function: &Value, heap: &Heap) -> Value {
    heap.prototype_of(heap.function_realm(function), "Function").map_or(Value::Null, Value::Object)
}

/// The value a prototype chain id belongs to: a function or array whose
/// object it is, or that object.
pub(super) fn holder_value(heap: &Heap, id: usize) -> Value {
    heap.function_for_holder(id).unwrap_or_else(|| heap.chain_value(id))
}

pub(super) fn function_holder_prototype(heap: &mut Heap, dynamic: bool, index: usize) -> Value {
    let holder = heap.function_object_mut(dynamic, index);
    match heap.get_proto(holder) {
        Some(parent) => holder_value(heap, parent),
        None => Value::Null,
    }
}

/// `Object.prototype.toString`: an own or inherited `Symbol.toStringTag` names the
/// receiver, a getter for it included.
pub fn to_string_op(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    use super::native_call::{self, NativeStep};
    let Some(this) = args.first().cloned() else { return Ok(to_string(args, ctx.heap)) };
    if matches!(this, Value::Undefined | Value::Null) {
        return Ok(to_string(args, ctx.heap));
    }
    let step = native_call::get_with(
        this.clone(),
        "Symbol.toStringTag",
        ctx.heap,
        vec![this],
        |state, tag, heap| {
            NativeStep::Done(match tag {
                Value::String(tag) => Value::String(JsStr::from(format!("[object {tag}]"))),
                _ => to_string(&state, heap),
            })
        },
        |_, thrown, _| NativeStep::Throw(thrown),
    );
    native_call::run(step, ctx.heap)
}

/// The name a value has without a tag.
pub fn to_string(args: &[Value], heap: &mut Heap) -> Value {
    let tag = match args.first() {
        Some(Value::Object(id)) if heap.wrapped_primitive(*id).is_some() => match heap.wrapped_primitive(*id) {
            Some(Value::String(_)) => "String",
            Some(Value::Bool(_)) => "Boolean",
            Some(Value::Number(_) | Value::Int(_)) => "Number",
            _ => "Object",
        },
        Some(Value::Object(id)) => {
            if let Some(view) = heap.typed_view(*id) {
                view.kind.name()
            } else if heap.is_array_buffer(*id) {
                "ArrayBuffer"
            } else if heap.data_view(*id).is_some() {
                "DataView"
            } else if heap.is_error_object(*id) {
                "Error"
            } else if super::internal::is_arguments_object(heap, *id) {
                "Arguments"
            } else if matches!(heap.get_prop(*id, "__regexp_pattern"), Value::String(_)) {
                "RegExp"
            } else if matches!(heap.get_prop(*id, "__call__"), Value::Builtin(_)) {
                "Function"
            } else {
                "Object"
            }
        }
        Some(Value::Function(_))
        | Some(Value::DynamicFunction(_))
        | Some(Value::Builtin(_))
        | Some(Value::BoundBuiltin(_, _, _))
        | Some(Value::BoundFunction(_)) => "Function",
        Some(Value::Array(_)) => "Array",
        Some(Value::Date(_)) => "Date",
        Some(Value::String(_)) => "String",
        Some(Value::Number(_)) | Some(Value::Int(_)) => "Number",
        Some(Value::Bool(_)) => "Boolean",
        Some(Value::Null) => "Null",
        Some(Value::Undefined | Value::Uninit) => "Undefined",
        Some(Value::Map(_) | Value::Set(_) | Value::BigInt(_) | Value::Symbol(_) | Value::Generator(_) | Value::Promise(_) | Value::Cell(_)) | None => "Object",
    };
    Value::String(JsStr::from(format!("[object {}]", tag)))
}

/// `Object.prototype.valueOf`: the receiver itself.
/// `Object.prototype.toLocaleString`: calls the receiver's `toString`.
pub fn to_locale_string(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    use super::native_call::{self, NativeStep};
    let this = args.first().cloned().unwrap_or(Value::Undefined);
    let step = native_call::get_with(
        this.clone(),
        "toString",
        ctx.heap,
        vec![this],
        |state, method, heap| {
            if !super::is_callable_value(&method, heap) {
                let message = Value::String(JsStr::from("toString is not a function".to_string()));
                return NativeStep::Throw(super::error::type_error(&[message], heap));
            }
            NativeStep::call_with(method, state[0].clone(), Vec::new(), Vec::new(), |_, result, _| NativeStep::Done(result))
        },
        |_, thrown, _| NativeStep::Throw(thrown),
    );
    native_call::run(step, ctx.heap)
}

pub fn value_of(args: &[Value], heap: &mut Heap) -> Value {
    to_object(&args[..args.len().min(1)], heap)
}

/// `Object.prototype.isPrototypeOf(v)`: whether the receiver is on `v`'s
/// prototype chain.
pub fn is_prototype_of_op(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    if matches!(args.first(), None | Some(Value::Undefined | Value::Null)) && args.get(1).is_some_and(super::native_call::is_object) {
        let message = Value::String(JsStr::from("Cannot convert undefined or null to object".to_string()));
        return Err(super::BuiltinError::Throw(super::error::type_error(&[message], ctx.heap)));
    }
    match args {
        [this, value, ..] if super::proxy::is_proxy_object(value, ctx.heap) => {
            super::native_call::run(super::instanceof::on_chain(value.clone(), this.clone()), ctx.heap)
        }
        _ => Ok(is_prototype_of(args, ctx.heap)),
    }
}

/// The same for a value that is no proxy.
pub fn is_prototype_of(args: &[Value], heap: &mut Heap) -> Value {
    let Some(this) = args.first().cloned() else { return Value::Bool(false) };
    let Some(mut current) = args.get(1).cloned() else { return Value::Bool(false) };
    if !super::native_call::is_object(&current) {
        return Value::Bool(false);
    }
    for _ in 0..10_000 {
        current = get_prototype_of(&[current], heap);
        if matches!(current, Value::Null | Value::Undefined) {
            return Value::Bool(false);
        }
        if same_value(&current, &this) {
            return Value::Bool(true);
        }
    }
    Value::Bool(false)
}

/// `object.#name` on an object that does not have the private name is a TypeError.
/// The value of `extends`: null, or a constructor.
pub fn class_heritage(args: &[Value], ctx: &mut builtins::BuiltinContext) -> Result<Value, builtins::BuiltinError> {
    let parent = args.first().cloned().unwrap_or(Value::Undefined);
    if matches!(parent, Value::Null) || builtins::is_constructor(&parent, ctx.program, ctx.heap) {
        return Ok(parent);
    }
    let message = Value::String(JsStr::from("Class extends value is not a constructor or null".to_string()));
    Err(builtins::BuiltinError::Throw(super::error::type_error(&[message], ctx.heap)))
}

/// The key of a static class member: a class cannot redefine its own `prototype`.
pub fn static_member_key(args: &[Value], ctx: &mut builtins::BuiltinContext) -> Result<Value, builtins::BuiltinError> {
    let key = args.first().cloned().unwrap_or(Value::Undefined);
    if matches!(&key, Value::String(text) if &**text == "prototype") {
        let message = Value::String(JsStr::from("Cannot redefine property: prototype".to_string()));
        return Err(builtins::BuiltinError::Throw(super::error::type_error(&[message], ctx.heap)));
    }
    Ok(key)
}

/// Makes a class prototype's own data properties (its methods and
/// `constructor`) non-enumerable, as class definitions create them.
pub fn hide_methods(args: &[Value], heap: &mut Heap) -> Value {
    use crate::runtime::heap::property_map::attr;
    let holder = match args.first() {
        Some(Value::Object(id)) => Some(*id),
        Some(Value::Function(index)) => heap.function_object(false, *index),
        Some(Value::DynamicFunction(index)) => heap.function_object(true, *index),
        _ => None,
    };
    if let Some(id) = holder.as_ref() {
        // With names after the target, only those keys are hidden.
        let named: Option<Vec<String>> = (args.len() > 1).then(|| args[1..].iter().map(|v| v.to_string()).collect());
        for key in heap.object_keys(*id) {
            if named.as_ref().is_some_and(|names| !names.contains(&key)) {
                continue;
            }
            if heap.own_js_accessor(*id, &key).is_none() {
                heap.set_own_property_attrs(*id, &key, attr::HIDDEN);
            }
        }
        // A class's `prototype` is fixed.
        if named.is_some_and(|names| names.iter().any(|name| name == "prototype")) {
            heap.set_own_property_attrs(*id, "prototype", 0);
        }
    }
    Value::Undefined
}

/// Closes the object that holds a function's own properties.
fn close_function(target: &Value, frozen: Option<bool>, heap: &mut Heap) {
    let _ = crate::vm::props::resolve_get_prop(target, "prototype", None, heap);
    if frozen.is_some() {
        heap.store_implied_function_props(target);
    }
    let Some(holder) = heap.function_holder(target) else { return };
    match frozen {
        Some(frozen) => heap.seal_object(holder, frozen),
        None => heap.prevent_extensions(holder),
    }
}

fn typed_array_with_elements(target: Option<&Value>, heap: &Heap) -> bool {
    matches!(target, Some(Value::Object(id)) if heap.typed_view(*id).is_some_and(|view| heap.typed_length(view) > 0))
}

/// Whether `[[PreventExtensions]]` of a typed array answers false: its length can still change.
pub(crate) fn typed_array_variable_length(target: Option<&Value>, heap: &Heap) -> bool {
    let Some(Value::Object(id)) = target else { return false };
    let Some(view) = heap.typed_view(*id) else { return false };
    view.tracking || heap.array_buffer_data(view.buffer).is_some_and(|data| data.max_length.is_some() && !data.shared)
}

pub(crate) fn variable_length_error(heap: &mut Heap) -> BuiltinError {
    BuiltinError::Throw(super::error::type_error(&[Value::String(JsStr::from("Cannot prevent extensions of array buffer views over resizable buffers"))], heap))
}

fn refuse_typed_elements(args: &[Value], ctx: &mut BuiltinContext, what: &str) -> Result<(), BuiltinError> {
    if typed_array_variable_length(args.first(), ctx.heap) {
        return Err(variable_length_error(ctx.heap));
    }
    if typed_array_with_elements(args.first(), ctx.heap) {
        prevent_extensions(args, ctx.heap);
        return Err(BuiltinError::Throw(super::error::type_error(&[Value::String(JsStr::from(format!("Cannot {what} array buffer views with elements")))], ctx.heap)));
    }
    Ok(())
}

pub fn freeze_checked(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    refuse_typed_elements(args, ctx, "freeze")?;
    Ok(freeze(args, ctx.heap))
}

pub fn seal_checked(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    refuse_typed_elements(args, ctx, "seal")?;
    Ok(seal(args, ctx.heap))
}

pub fn freeze(args: &[Value], heap: &mut Heap) -> Value {
    match args.first() {
        Some(Value::Object(id)) => heap.seal_object(*id, true),
        Some(Value::Array(id)) => heap.array_seal(*id, true),
        Some(function @ (Value::Function(_) | Value::DynamicFunction(_))) => close_function(function, Some(true), heap),
        Some(value @ (Value::Date(_) | Value::Promise(_) | Value::Map(_) | Value::Set(_))) => {
            if let Some(holder) = heap.exotic_object_mut(value) {
                heap.seal_object(holder, true);
            }
        }
        _ => {}
    }
    args.first().cloned().unwrap_or(Value::Undefined)
}

/// Whether a value is an object that is still extensible.
pub fn is_extensible(args: &[Value], heap: &mut Heap) -> Value {
    Value::Bool(match args.first() {
        Some(Value::Object(id)) => heap.is_extensible(*id),
        Some(Value::Array(id)) => heap.array_extensible(*id),
        Some(Value::Builtin(id)) => !super::is_thrower(*id),
        Some(function @ (Value::Function(_) | Value::DynamicFunction(_))) => heap.function_object(matches!(function, Value::DynamicFunction(_)), function_index(function)).is_none_or(|holder| heap.is_extensible(holder)),
        Some(Value::BoundBuiltin(..) | Value::BoundFunction(_)) => true,
        Some(value @ (Value::Date(_) | Value::Promise(_) | Value::Map(_) | Value::Set(_))) => heap.exotic_object(value).is_none_or(|holder| heap.is_extensible(holder)),
        _ => false,
    })
}

/// Primitives count as frozen and sealed.
pub fn is_frozen(args: &[Value], heap: &mut Heap) -> Value {
    Value::Bool(match args.first() {
        Some(Value::Object(id)) => !typed_array_with_elements(args.first(), heap) && heap.is_sealed_object(*id, true),
        Some(Value::Array(id)) => heap.array_is_sealed(*id, true),
        Some(function @ (Value::Function(_) | Value::DynamicFunction(_))) => closed_function(function, true, heap),
        Some(value @ (Value::Date(_) | Value::Promise(_) | Value::Map(_) | Value::Set(_))) => heap.exotic_object(value).is_some_and(|holder| heap.is_sealed_object(holder, true)),
        _ => true,
    })
}

fn function_index(function: &Value) -> usize {
    match function {
        Value::Function(index) | Value::DynamicFunction(index) => *index,
        _ => 0,
    }
}

fn closed_function(function: &Value, frozen: bool, heap: &Heap) -> bool {
    let dynamic = matches!(function, Value::DynamicFunction(_));
    heap.function_object(dynamic, function_index(function)).is_some_and(|holder| heap.is_sealed_object(holder, frozen))
}

pub fn is_sealed(args: &[Value], heap: &mut Heap) -> Value {
    Value::Bool(match args.first() {
        Some(Value::Object(id)) => !typed_array_with_elements(args.first(), heap) && heap.is_sealed_object(*id, false),
        Some(Value::Array(id)) => heap.array_is_sealed(*id, false),
        Some(function @ (Value::Function(_) | Value::DynamicFunction(_))) => closed_function(function, false, heap),
        Some(value @ (Value::Date(_) | Value::Promise(_) | Value::Map(_) | Value::Set(_))) => heap.exotic_object(value).is_some_and(|holder| heap.is_sealed_object(holder, false)),
        _ => true,
    })
}

pub fn has_own(args: &[Value], heap: &mut Heap) -> Value {
    let key = args
        .get(1)
        .map(|v| to_prop_key_with_heap(v, heap))
        .unwrap_or_default();
    if internal::is_internal_property_name(&key) {
        return Value::Bool(false);
    }
    if key == "prototype" && let Some(target) = args.first() {
        heap.settle_prototype(target);
    }
    let result = has_own_property_for_target(args.first(), &key, heap);
    Value::Bool(result)
}

pub(super) fn is_typed_array_constructor(id: u32) -> bool {
    if crate::runtime::builtins::category(id) != "TypedArray" {
        return false;
    }
    let name = crate::runtime::builtins::name(id);
    name != "ArrayBuffer" && name != "DataView"
}

pub fn is_same_value(args: &[Value], _heap: &mut Heap) -> Value {
    let args = if args.len() >= 3 { &args[1..] } else { args };
    let a = args.first().unwrap_or(&Value::Undefined);
    let b = args.get(1).unwrap_or(&Value::Undefined);
    Value::Bool(same_value(a, b))
}

pub(crate) fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            if x.is_nan() && y.is_nan() {
                return true;
            }
            if *x == 0.0 && *y == 0.0 {
                return x.is_sign_positive() == y.is_sign_positive();
            }
            x == y
        }
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Int(x), Value::Number(y)) => {
            (*x as f64) == *y && !y.is_nan() && (*x != 0 || y.is_sign_positive())
        }
        (Value::Number(x), Value::Int(y)) => {
            *x == (*y as f64) && !x.is_nan() && (*y != 0 || x.is_sign_positive())
        }
        _ => a == b,
    }
}

pub fn get_own_property_descriptor(args: &[Value], heap: &mut Heap) -> Value {
    object_descriptors::get_own_property_descriptor(args, heap)
}

pub fn get_own_property_names(args: &[Value], heap: &mut Heap) -> Value {
    object_descriptors::get_own_property_names(args, heap)
}

pub fn object_get_own_property_symbols(
    args: &[Value],
    ctx: &mut builtins::BuiltinContext<'_>,
) -> Result<Value, builtins::BuiltinError> {
    let target = require_object_coercible(args, ctx)?;
    Ok(object_descriptors::get_own_property_symbols(&[target], ctx.heap))
}

pub fn define_property(args: &[Value], heap: &mut Heap) -> Value {
    object_descriptors::define_property(args, heap)
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Heap;

    #[test]
    fn get_prototype_of_array_is_array_prototype() {
        let mut heap = Heap::new();
        let arr = heap.alloc_array();
        let proto = get_prototype_of(&[Value::Array(arr)], &mut heap);
        assert_eq!(proto, heap.array_prototype_value());
        assert_ne!(proto, Value::Null);
    }

    #[test]
    fn keys_and_own_names_of_string_list_indices() {
        let mut heap = Heap::new();
        let text = Value::String(JsStr::from("ab".to_string()));
        let Value::Array(keys) = keys(&[text.clone()], &mut heap) else { panic!() };
        assert_eq!(heap.array_elements(keys).unwrap(), &[Value::String("0".into()), Value::String("1".into())]);
        let Value::Array(names) = super::object_descriptors::get_own_property_names(&[text], &mut heap) else { panic!() };
        assert_eq!(heap.array_elements(names).unwrap().len(), 3);
    }

    #[test]
    fn to_string_tags_regexp_objects() {
        let mut heap = Heap::new();
        let re = heap.alloc_regexp();
        heap.set_prop(re, "__regexp_pattern", Value::String(JsStr::from("x".to_string())));
        assert_eq!(to_string(&[Value::Object(re)], &mut heap), Value::String(JsStr::from("[object RegExp]".to_string())));
    }

    #[test]
    fn property_is_enumerable_returns_false_for_builtin_name_and_length() {
        let mut heap = Heap::new();
        let map_id = crate::runtime::builtins::resolve("Array", "map").expect("map");
        assert_eq!(
            property_is_enumerable(
                &[Value::Builtin(map_id), Value::String(JsStr::from("name".to_string()))],
                &mut heap,
            ),
            Value::Bool(false)
        );
        assert_eq!(
            property_is_enumerable(
                &[Value::Builtin(map_id), Value::String(JsStr::from("length".to_string()))],
                &mut heap,
            ),
            Value::Bool(false)
        );
    }

    #[test]
    fn get_own_property_descriptor_for_escape_builtin_length() {
        let mut heap = Heap::new();
        let escape_id = crate::runtime::builtins::resolve("Global", "escape").expect("escape");
        let descriptor = get_own_property_descriptor(
            &[
                Value::Builtin(escape_id),
                Value::String(JsStr::from("length".to_string())),
            ],
            &mut heap,
        );
        let descriptor_id = match descriptor {
            Value::Object(id) => id,
            other => panic!("expected descriptor object, got {:?}", other),
        };
        assert_eq!(
            heap.get_prop(descriptor_id, "value"),
            Value::Int(1),
            "escape.length must be 1"
        );
        assert_eq!(
            heap.get_prop(descriptor_id, "enumerable"),
            Value::Bool(false)
        );
        assert_eq!(heap.get_prop(descriptor_id, "writable"), Value::Bool(false));
        assert_eq!(
            heap.get_prop(descriptor_id, "configurable"),
            Value::Bool(true)
        );
    }

    #[test]
    fn get_own_property_descriptor_for_builtin_method() {
        let mut heap = Heap::new();
        let obj_id = heap.alloc_object();
        let map_id = crate::runtime::builtins::resolve("Array", "map").expect("map");
        heap.set_prop(obj_id, "map", Value::Builtin(map_id));
        let descriptor = get_own_property_descriptor(
            &[Value::Object(obj_id), Value::String(JsStr::from("map".to_string()))],
            &mut heap,
        );
        let descriptor_id = match descriptor {
            Value::Object(id) => id,
            other => panic!("expected descriptor object, got {:?}", other),
        };
        assert_eq!(
            heap.get_prop(descriptor_id, "value"),
            Value::Builtin(map_id),
            "descriptor.value must be the callable builtin"
        );
    }

    #[test]
    fn get_own_property_descriptor_for_function_name() {
        let mut heap = Heap::new();
        heap.set_function_prop(0, "name", Value::String(JsStr::from("fn".to_string())));
        let descriptor = get_own_property_descriptor(
            &[Value::Function(0), Value::String(JsStr::from("name".to_string()))],
            &mut heap,
        );
        let descriptor_id = match descriptor {
            Value::Object(id) => id,
            other => panic!("expected descriptor object, got {:?}", other),
        };
        assert_eq!(
            heap.get_prop(descriptor_id, "value"),
            Value::String(JsStr::from("fn".to_string()))
        );
        assert_eq!(heap.get_prop(descriptor_id, "writable"), Value::Bool(false));
        assert_eq!(
            heap.get_prop(descriptor_id, "enumerable"),
            Value::Bool(false)
        );
        assert_eq!(
            heap.get_prop(descriptor_id, "configurable"),
            Value::Bool(true)
        );
    }

    #[test]
    fn get_own_property_symbols_finds_well_known_iterator_key() {
        let result = crate::driver::Driver::run(
            "function main() { let o = {}; o[Symbol.iterator] = 1; return Object.getOwnPropertySymbols(o)[0] === Symbol.iterator ? 1 : 0; }",
        )
        .expect("run");
        assert_eq!(result, 1, "core-js detects native symbols through getOwnPropertySymbols");
    }

    #[test]
    fn a_promise_has_promise_prototype_for_its_prototype() {
        let result = crate::driver::Driver::run(
            "function main() { const p = new Promise(function () {}); let r = 0; if (Object.getPrototypeOf(p) === Promise.prototype) r += 1; if (Object.getPrototypeOf(Promise.resolve(1)) === Promise.prototype) r += 2; if (Reflect.getPrototypeOf(p) === Promise.prototype) r += 4; return r; }",
        )
        .expect("run");
        assert_eq!(result, 7);
    }

    #[test]
    fn generator_objects_inherit_iterator_prototype() {
        let result = crate::driver::Driver::run(
            "function main() { function* g() { yield 1; } let it = g(); let r = 0; if (Object.getPrototypeOf(it) !== null) r += 1; if (typeof it[Symbol.iterator] === 'function') r += 2; if (it[Symbol.iterator]() === it) r += 4; return r; }",
        )
        .expect("run");
        assert_eq!(result, 7, "generator objects have a prototype that inherits Symbol.iterator");
    }

    #[test]
    fn a_generator_is_not_resumed_while_it_runs_or_after_it_throws() {
        let result = crate::driver::Driver::run(
            "function main() { let r = 0; let it; function* g() { try { it.next(); } catch (e) { if (e instanceof TypeError) r += 1; } yield 5; throw 7; } it = g(); if (it.next().value === 5) r += 2; try { it.next(); } catch (e) { if (e === 7) r += 4; } if (it.next().done) r += 8; return r; }",
        )
        .expect("run");
        assert_eq!(result, 15);
    }

    #[test]
    fn closures_share_captured_variables_with_a_suspended_generator() {
        let result = crate::driver::Driver::run(
            "function main() { let add; function* g(n) { add = d => { n += d; }; while (true) { yield n; n += 1; } } let it = g(10); let r = it.next().value; add(5); r = r * 100 + it.next().value; let fs = []; for (let i = 0; i < 3; i++) { fs.push(() => i++); } fs[0](); return r * 100 + fs[0]() * 10 + fs[2](); }",
        )
        .expect("run");
        assert_eq!(result, 101612);
    }

    #[test]
    fn an_arrow_function_uses_the_arguments_around_it() {
        let result = crate::driver::Driver::run(
            "function main() { function f(a) { return (b => b * 100 + arguments[0] * 10 + arguments.length)(3); } return f(1, 2); }",
        )
        .expect("run");
        assert_eq!(result, 312);
    }

    #[test]
    fn inherited_call_slot_does_not_make_an_object_callable() {
        let result = crate::driver::Driver::run("function main() { let o = Object.create(Math.max); let r = 0; if (typeof o === 'object') r += 1; try { o(1); } catch (e) { r += 2; } return r; }").expect("run");
        assert_eq!(result, 3, "an object only inheriting a builtin's call slot is not callable");
    }

    #[test]
    fn json_parse_converts_its_argument_to_a_string() {
        let result = crate::driver::Driver::run("function main() { return JSON.parse(null) === null && JSON.parse(12) === 12 ? 1 : 0; }").expect("run");
        assert_eq!(result, 1, "JSON.parse applies ToString to its argument");
    }

    #[test]
    fn array_likes_read_length_and_elements_through_getters() {
        let result = crate::driver::Driver::run(
            "function main() { let p = { get length() { return 2; } }; let b = Object.create(p); b[0] = 'c'; b[1] = 'd'; let r = 0; if (Array.from(b).join(',') === 'c,d') r += 1; if (Array.prototype.join.call(b, '-') === 'c-d') r += 2; if (Array.prototype.map.call(b, function (x) { return x + '!'; }).join(',') === 'c!,d!') r += 4; if (String.raw({ raw: b }) === 'cd') r += 8; return r; }",
        )
        .expect("run");
        assert_eq!(result, 15, "array-likes with an inherited getter length read through the property protocol");
    }

    #[test]
    fn array_from_closes_the_iterator_when_the_mapper_throws() {
        let result = crate::driver::Driver::run(
            "function main() { let closed = 0; let it = { next() { return { done: false, value: 1 }; }, return() { closed = 1; return {}; }, [Symbol.iterator]() { return this; } }; try { Array.from(it, function () { throw 2; }); } catch (e) {} return closed; }",
        )
        .expect("run");
        assert_eq!(result, 1, "IteratorClose runs when the Array.from mapping function throws");
    }

    #[test]
    fn strings_have_a_code_point_iterator() {
        let result = crate::driver::Driver::run(
            "function main() { let r = 0; if (typeof 'a'[Symbol.iterator] === 'function') r += 1; if (typeof String.prototype[Symbol.iterator] === 'function') r += 2; let n = 0; for (let c of 'a\\uD83D\\uDE00b') n++; if (n === 3) r += 4; return r; }",
        )
        .expect("run");
        assert_eq!(result, 7, "string primitives and String.prototype expose Symbol.iterator");
    }

    #[test]
    fn builtin_constructor_prototype_is_read_only() {
        let result = crate::driver::Driver::run(
            "function main() { let keep = RegExp.prototype; RegExp.prototype = {}; let r = 0; if (RegExp.prototype === keep) r += 1; if (!Object.getOwnPropertyDescriptor(RegExp, 'prototype').writable) r += 2; return r; }",
        )
        .expect("run");
        assert_eq!(result, 3, "a built-in constructor's prototype ignores sloppy assignment");
    }

    #[test]
    fn intrinsics_survive_replacing_their_globals() {
        let result = crate::driver::Driver::run(
            "function main() { let keep = { Object: Object, Function: Function, RegExp: RegExp, TypeError: TypeError, Map: Map, Set: Set }; function Fake() {} for (let k of ['Object', 'Function', 'RegExp', 'Error', 'TypeError', 'Map', 'Set', 'String', 'Date', 'Iterator', 'Promise', 'WeakMap']) { globalThis[k] = Fake; } let r = 0; if (keep.Object.getPrototypeOf({}) === keep.Object.prototype) r += 1; if (/a/ instanceof keep.RegExp) r += 2; if (keep.Object.getPrototypeOf(function () {}) === keep.Function.prototype) r += 4; try { null.x; } catch (e) { if (e instanceof keep.TypeError) r += 8; } if (new keep.Map() instanceof keep.Map) r += 16; if (({}).constructor === keep.Object) r += 32; if (keep.Object.getPrototypeOf(new keep.Set()) === keep.Set.prototype) r += 64; return r; }",
        )
        .expect("run");
        assert_eq!(result, 127, "literals, functions, errors and collections use the built-in intrinsics");
    }

    #[test]
    fn iterator_objects_keep_their_prototype_when_iterator_global_is_replaced() {
        let result = crate::driver::Driver::run(
            "function main() { function Iter() {} Iter.prototype = {}; globalThis.Iterator = Iter; return Object.getPrototypeOf(new Map().entries()) === null ? 0 : 1; }",
        )
        .expect("run");
        assert_eq!(result, 1, "core-js replaces the Iterator global; built-in iterators must still inherit");
    }

    #[test]
    fn get_own_property_symbols_lists_named_and_user_symbols() {
        let mut heap = Heap::new();
        let object_id = heap.alloc_object();
        let iterator = heap.alloc_symbol(Some("Symbol.getOwnSymbolsTest".to_string()));
        let user = heap.alloc_user_symbol(Some("mine".to_string()));
        let iterator_key = heap.symbol_property_key(iterator);
        let user_key = heap.symbol_property_key(user);
        heap.set_prop(object_id, "x", Value::Int(1));
        heap.set_prop(object_id, &iterator_key, Value::Int(2));
        heap.set_prop(object_id, &user_key, Value::Int(3));
        let Value::Array(symbols) = object_descriptors::get_own_property_symbols(&[Value::Object(object_id)], &mut heap) else {
            panic!("expected array");
        };
        assert_eq!(heap.array_len(symbols), 2);
        let listed: Vec<usize> = (0..2)
            .filter_map(|i| match heap.get_array_prop(symbols, &i.to_string()) {
                Value::Symbol(id) => Some(id),
                _ => None,
            })
            .collect();
        assert!(listed.contains(&iterator) && listed.contains(&user), "listed {listed:?}");
    }

    #[test]
    fn get_own_property_names_for_object() {
        let mut heap = Heap::new();
        let object_id = heap.alloc_object();
        heap.set_prop(object_id, "x", Value::Int(1));
        heap.set_prop(object_id, "y", Value::Int(2));
        let result = get_own_property_names(&[Value::Object(object_id)], &mut heap);
        let names_array = match result {
            Value::Array(id) => id,
            other => panic!("expected array, got {:?}", other),
        };
        let first = heap.get_array_prop(names_array, "0");
        let second = heap.get_array_prop(names_array, "1");
        assert!(
            (first == Value::String(JsStr::from("x".to_string())) && second == Value::String(JsStr::from("y".to_string())))
                || (first == Value::String(JsStr::from("y".to_string()))
                    && second == Value::String(JsStr::from("x".to_string())))
        );
    }

    #[test]
    fn property_is_enumerable_is_false_for_builtin_method_on_string_prototype() {
        let mut heap = Heap::new();
        let string_ctor = heap.intrinsic("String");
        let string_proto = match string_ctor {
            Value::Object(id) => heap.get_prop(id, "prototype"),
            _ => Value::Undefined,
        };
        let string_proto_id = match string_proto {
            Value::Object(id) => id,
            other => panic!("expected String.prototype object, got {:?}", other),
        };
        let result = property_is_enumerable(
            &[
                Value::Object(string_proto_id),
                Value::String(JsStr::from("big".to_string())),
            ],
            &mut heap,
        );
        assert_eq!(result, Value::Bool(false));
    }
}

fn collection_prototype(heap: &Heap, constructor: &str) -> Value {
    heap.prototype_of(0, constructor).map_or(Value::Null, Value::Object)
}

/// `Object.create(O, Properties)`: the prototype must be an object or null,
/// and a `Properties` argument other than undefined defines properties.
pub fn create_checked(args: &[Value], ctx: &mut builtins::BuiltinContext) -> Result<Value, builtins::BuiltinError> {
    let prototype = match args.first() {
        Some(Value::Null) => None,
        Some(value @ (Value::Object(_) | Value::Array(_) | Value::Function(_) | Value::DynamicFunction(_) | Value::BoundFunction(..))) => ctx.heap.chain_object(value),
        // Maps, dates and other objects without an object id have no
        // prototype slot here; they read as having no prototype.
        Some(Value::Builtin(_) | Value::BoundBuiltin(..) | Value::Map(_) | Value::Set(_) | Value::Date(_)) => None,
        _ => {
            return Err(builtins::BuiltinError::Throw(builtins::error::type_error(
                &[Value::String(JsStr::from("Object prototype may only be an Object or null".to_string()))],
                ctx.heap,
            )));
        }
    };
    let id = ctx.heap.alloc_object_with_prototype(prototype);
    let properties = args.get(1).cloned().unwrap_or(Value::Undefined);
    if !matches!(properties, Value::Undefined) {
        let step = object_descriptors::define_properties_step(Value::Object(id), properties, ctx.heap);
        return super::native_call::run(step, ctx.heap);
    }
    Ok(Value::Object(id))
}

/// `%ThrowTypeError%`: the getter and setter of `callee` on strict
/// `arguments` objects.
pub fn throw_type_error(
    args: &[Value],
    ctx: &mut super::BuiltinContext,
) -> Result<Value, super::BuiltinError> {
    if matches!(args.first(), Some(Value::Function(_) | Value::DynamicFunction(_))) {
        return super::function_proto::restricted_property(args, ctx);
    }
    Err(super::BuiltinError::Throw(super::error::type_error(
        &[Value::String(
            JsStr::from("'caller', 'callee', and 'arguments' properties may not be accessed on strict mode functions or the arguments objects for calls to them".to_string(),
        ))],
        ctx.heap,
    )))
}

/// `Object.prototype.__proto__` getter: the receiver's prototype, a primitive
/// receiver first converted to its wrapper.
pub fn proto_get(args: &[Value], heap: &mut Heap) -> Value {
    let receiver = args.first().cloned().unwrap_or(Value::Undefined);
    let wrapper = match &receiver {
        Value::String(_) => "String",
        Value::Number(_) | Value::Int(_) => "Number",
        Value::Bool(_) => "Boolean",
        Value::BigInt(_) => "BigInt",
        Value::Symbol(_) => "Symbol",
        _ => "",
    };
    if !wrapper.is_empty() {
        return match heap.intrinsic(wrapper) {
            Value::Object(ctor) => heap.get_prop(ctor, "prototype"),
            _ => Value::Null,
        };
    }
    get_prototype_of(&[receiver], heap)
}

/// `Object.prototype.__proto__` setter: an object or null value replaces the
/// receiver's prototype; anything else, or a primitive receiver, is ignored.
pub fn proto_set(args: &[Value], ctx: &mut builtins::BuiltinContext) -> Result<Value, BuiltinError> {
    let receiver = args.first().cloned().unwrap_or(Value::Undefined);
    let value = args.get(1).cloned().unwrap_or(Value::Undefined);
    if matches!(receiver, Value::Undefined | Value::Null) {
        return Err(BuiltinError::Throw(super::error::type_error(&[Value::String(JsStr::from("Object.prototype.__proto__ called on null or undefined".to_string()))], ctx.heap)));
    }
    if matches!(value, Value::Null) || super::native_call::is_object(&value) {
        if super::native_call::is_object(&receiver) && matches!(set_prototype_of(&[receiver.clone(), value], ctx.heap), Value::Bool(false)) && matches!(receiver, Value::Object(_)) {
            return Err(BuiltinError::Throw(super::error::type_error(&[Value::String(JsStr::from("Cannot set the prototype of this object".to_string()))], ctx.heap)));
        }
    }
    Ok(Value::Undefined)
}

#[cfg(test)]
mod assign_tests {
    use super::*;

    #[test]
    fn a_frozen_target_refuses_and_a_plain_one_takes_the_value() {
        let mut heap = Heap::new();
        let plain = Value::Object(heap.alloc_object());
        assert!(matches!(strict_store(&plain, "a", Value::Int(1), &mut heap), Stored::Done));
        let frozen = heap.alloc_object();
        heap.set_prop(frozen, "a", Value::Int(1));
        heap.seal_object(frozen, true);
        let frozen = Value::Object(frozen);
        assert!(matches!(strict_store(&frozen, "a", Value::Int(2), &mut heap), Stored::Refused(_)));
        assert!(matches!(strict_store(&frozen, "b", Value::Int(2), &mut heap), Stored::Refused(_)));
    }

    #[test]
    fn a_setter_is_returned_to_be_called() {
        let mut heap = Heap::new();
        let id = heap.alloc_object();
        heap.define_js_accessor(id, "s", Some(Value::Undefined), Some(Value::Int(9)));
        assert!(matches!(strict_store(&Value::Object(id), "s", Value::Int(1), &mut heap), Stored::Setter(Value::Int(9), _)));
        heap.define_js_accessor(id, "g", Some(Value::Int(1)), Some(Value::Undefined));
        assert!(matches!(strict_store(&Value::Object(id), "g", Value::Int(1), &mut heap), Stored::Refused(_)));
    }
}

#[cfg(test)]
mod typed_integrity_tests {
    fn run(source: &str) -> String {
        crate::driver::Driver::run_to_string(source).expect("run")
    }

    #[test]
    fn freezing_typed_array_with_elements_closes_it_then_throws() {
        assert_eq!(
            run("function main() { const view = new Int32Array(2); let threw = false; try { Object.freeze(view); } catch (e) { threw = e instanceof TypeError; } return [threw, Object.isExtensible(view), Object.isFrozen(view), Object.isSealed(view), Object.isFrozen(Object.preventExtensions(new Int32Array(0)))].join(); }"),
            "true,false,false,false,true"
        );
    }

    #[test]
    fn typed_array_over_resizable_buffer_cannot_be_closed() {
        assert_eq!(
            run("function main() { const rab = new ArrayBuffer(4, { maxByteLength: 8 }); const fixed = new Uint8Array(new ArrayBuffer(4)); let threw = 0; try { Object.preventExtensions(new Uint8Array(rab, 0, 4)); } catch (e) { threw = e instanceof TypeError ? 1 : 0; } return [threw, Reflect.preventExtensions(new Uint8Array(rab)), Reflect.preventExtensions(fixed)].join(); }"),
            "1,false,true"
        );
    }
}
