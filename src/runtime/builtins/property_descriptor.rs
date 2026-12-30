//! `ToPropertyDescriptor`: reads the six fields of a descriptor object in
//! spec order, inherited ones included, calling getters on the way.
use super::native_call::{self, NativeStep};
use crate::runtime::heap::Slot;
use super::{error, is_callable_value, is_truthy};
use crate::runtime::{Heap, JsStr, Value};

/// `FromPropertyDescriptor`: a fresh object with the present fields in specification order.
pub(crate) fn to_object(descriptor: &Descriptor, heap: &mut Heap) -> Value {
    let id = heap.alloc_object();
    if let Some(value) = &descriptor.value {
        heap.set_prop(id, "value", value.clone());
    }
    if let Some(writable) = descriptor.writable {
        heap.set_prop(id, "writable", Value::Bool(writable));
    }
    if let Some(get) = &descriptor.get {
        heap.set_prop(id, "get", get.clone());
    }
    if let Some(set) = &descriptor.set {
        heap.set_prop(id, "set", set.clone());
    }
    if let Some(enumerable) = descriptor.enumerable {
        heap.set_prop(id, "enumerable", Value::Bool(enumerable));
    }
    if let Some(configurable) = descriptor.configurable {
        heap.set_prop(id, "configurable", Value::Bool(configurable));
    }
    Value::Object(id)
}

/// The fields a property descriptor object gives.
#[derive(Default)]
pub(crate) struct Descriptor {
    pub value: Option<Value>,
    pub writable: Option<bool>,
    pub get: Option<Value>,
    pub set: Option<Value>,
    pub enumerable: Option<bool>,
    pub configurable: Option<bool>,
}

impl Descriptor {
    pub fn is_accessor(&self) -> bool {
        self.get.is_some() || self.set.is_some()
    }

    pub fn is_data(&self) -> bool {
        self.value.is_some() || self.writable.is_some()
    }

    pub fn held(&self, out: &mut Vec<Value>) {
        out.extend(self.value.iter().chain(&self.get).chain(&self.set).cloned());
    }

    fn store(&mut self, field: usize, value: Value) {
        match field {
            0 => self.enumerable = Some(is_truthy(&value)),
            1 => self.configurable = Some(is_truthy(&value)),
            2 => self.value = Some(value),
            3 => self.writable = Some(is_truthy(&value)),
            4 => self.get = Some(value),
            _ => self.set = Some(value),
        }
    }
}

const FIELDS: [&str; 6] = ["enumerable", "configurable", "value", "writable", "get", "set"];

/// The values a continuation captured; one value needs no allocation.
pub(super) enum Kept {
    One(Value),
    Many(Vec<Value>),
}

impl Kept {
    fn extend_into(&self, out: &mut Vec<Value>) {
        match self {
            Kept::One(value) => out.push(value.clone()),
            Kept::Many(values) => out.extend(values.iter().cloned()),
        }
    }
}

impl From<Value> for Kept {
    fn from(value: Value) -> Self {
        Kept::One(value)
    }
}

impl From<Vec<Value>> for Kept {
    fn from(values: Vec<Value>) -> Self {
        Kept::Many(values)
    }
}

pub(super) type DescriptorThen = Box<dyn FnOnce(Descriptor, &mut Heap) -> NativeStep>;

fn has_property(source: &Value, key: &str, heap: &Heap) -> bool {
    match source {
        Value::Object(id) => heap.object_has_property(*id, key),
        Value::Array(id) => heap.array_has_own_property(*id, key) || heap.setter_holder(source, "").is_some_and(|proto| heap.object_has_property(proto, key)),
        other => heap.property_holder(other).is_some_and(|id| heap.object_has_property(id, key)),
    }
}

fn getter(source: &Value, key: &str, heap: &Heap) -> Option<Value> {
    let holder = match source {
        Value::Array(_) => heap.setter_holder(source, "")?,
        other => heap.property_holder(other)?,
    };
    heap.accessor_getter(holder, key)
}

struct Reading {
    source: Value,
    descriptor: Descriptor,
    field: usize,
    kept: Kept,
    then: DescriptorThen,
}

impl Reading {
    fn through_proxy(mut self, heap: &mut Heap) -> NativeStep {
        let field = self.field;
        self.field += 1;
        let key = heap.property_key_value(FIELDS[field]);
        let mut held = Vec::new();
        self.kept.extend_into(&mut held);
        held.push(self.source.clone());
        held.push(key.clone());
        self.descriptor.held(&mut held);
        let has = super::resolve("Reflect", "has").unwrap_or_default();
        let get = super::resolve("Reflect", "get").unwrap_or_default();
        let source = self.source.clone();
        NativeStep::call_held(
            Value::Builtin(has),
            Value::Undefined,
            vec![source.clone(), key.clone()],
            held.clone(),
            Box::new(move |present, heap| {
                if !is_truthy(&present) {
                    return self.advance(heap);
                }
                NativeStep::call_held(
                    Value::Builtin(get),
                    Value::Undefined,
                    vec![source, key],
                    held,
                    Box::new(move |value, heap| {
                        self.descriptor.store(field, value);
                        self.advance(heap)
                    }),
                )
            }),
        )
    }

    fn advance(mut self, heap: &mut Heap) -> NativeStep {
        while self.field < FIELDS.len() {
            let key = FIELDS[self.field];
            if matches!(&self.source, Value::Object(id) if heap.is_proxy_object(*id)) {
                return self.through_proxy(heap);
            }
            let slot = match &self.source {
                Value::Object(id) => heap.find_slot(*id, key),
                other => has_property(other, key, heap).then(|| match getter(other, key, heap) {
                    Some(found) => Slot::Getter(found),
                    None => Slot::Data(crate::vm::props::resolve_get_prop(other, key, None, heap)),
                }),
            };
            let Some(slot) = slot else {
                self.field += 1;
                continue;
            };
            if let Slot::Getter(found) = slot {
                let field = self.field;
                self.field += 1;
                if matches!(found, Value::Undefined) {
                    self.descriptor.store(field, Value::Undefined);
                    continue;
                }
                let mut held = Vec::new();
                self.kept.extend_into(&mut held);
                held.push(self.source.clone());
                self.descriptor.held(&mut held);
                let this = self.source.clone();
                return NativeStep::call_held(
                    found,
                    this,
                    Vec::new(),
                    held,
                    Box::new(move |result, heap| {
                        self.descriptor.store(field, result);
                        self.advance(heap)
                    }),
                );
            }
            let Slot::Data(value) = slot else { unreachable!() };
            self.descriptor.store(self.field, value);
            self.field += 1;
        }
        let Reading { descriptor, then, .. } = self;
        match validated(descriptor, heap) {
            Ok(descriptor) => then(descriptor, heap),
            Err(message) => type_error(heap, message),
        }
    }
}

fn validated(descriptor: Descriptor, heap: &Heap) -> Result<Descriptor, String> {
    for accessor in [&descriptor.get, &descriptor.set].into_iter().flatten() {
        if !matches!(accessor, Value::Undefined) && !is_callable_value(accessor, heap) {
            return Err(format!("Getter or setter must be a function: {accessor}"));
        }
    }
    if descriptor.is_accessor() && descriptor.is_data() {
        return Err("Invalid property descriptor. Cannot both specify accessors and a value or writable attribute".into());
    }
    Ok(descriptor)
}

fn type_error(heap: &mut Heap, message: String) -> NativeStep {
    NativeStep::Throw(error::type_error(&[Value::String(JsStr::from(message))], heap))
}

/// Reads a descriptor from a plain object without script: `None` when a getter is in the way.
pub(super) fn read_plain(source: &Value, heap: &Heap) -> Option<Result<Descriptor, String>> {
    let Value::Object(id) = source else { return None };
    if heap.is_proxy_object(*id) {
        return None;
    }
    let mut descriptor = Descriptor::default();
    for (field, key) in FIELDS.iter().enumerate() {
        match heap.find_slot(*id, key) {
            None => {}
            Some(Slot::Data(value)) => descriptor.store(field, value),
            Some(Slot::Getter(_)) => return None,
        }
    }
    Some(validated(descriptor, heap))
}

/// Reads `source` as a descriptor and goes on with it. `kept` lists every value `then` captured.
pub(super) fn read(source: Value, kept: impl Into<Kept>, heap: &mut Heap, then: DescriptorThen) -> NativeStep {
    if !native_call::is_object(&source) {
        return type_error(heap, "Property description must be an object".into());
    }
    Reading { source, descriptor: Descriptor::default(), field: 0, kept: kept.into(), then }.advance(heap)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inherited_fields_are_read() {
        let mut heap = Heap::new();
        let parent = heap.alloc_object();
        heap.set_prop(parent, "value", Value::Int(7));
        let child = heap.alloc_object_with_prototype(Some(parent));
        heap.set_prop(child, "enumerable", Value::Bool(true));
        let step = read(Value::Object(child), Vec::<Value>::new(), &mut heap, Box::new(|d, _| {
            assert_eq!(d.enumerable, Some(true));
            assert!(matches!(d.value, Some(Value::Int(7))));
            assert!(d.get.is_none());
            NativeStep::Done(Value::Undefined)
        }));
        assert!(matches!(step, NativeStep::Done(_)));
    }

    #[test]
    fn a_primitive_is_not_a_descriptor() {
        let mut heap = Heap::new();
        let step = read(Value::Int(1), Vec::<Value>::new(), &mut heap, Box::new(|_, _| NativeStep::Done(Value::Undefined)));
        assert!(matches!(step, NativeStep::Throw(_)));
    }
}
