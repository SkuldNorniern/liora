//! Prototypes of builtin-backed values. Maps, Sets, Dates, Promises and
//! Arrays store no prototype of their own, so a derived constructor that
//! binds `this` to one of them through `super(...)` records the prototype
//! here, keyed by the value's kind and id.

use super::Heap;
use crate::runtime::Value;

/// `(kind, id)` of a value whose prototype is kept in `Heap::exotic_prototypes`.
pub(crate) type ExoticKey = (u8, usize);

pub(crate) fn exotic_key(value: &Value) -> Option<ExoticKey> {
    match value {
        Value::Array(id) => Some((0, *id)),
        Value::Map(id) => Some((1, *id)),
        Value::Set(id) => Some((2, *id)),
        Value::Date(id) => Some((3, *id)),
        Value::Promise(id) => Some((4, *id)),
        Value::Generator(id) => Some((5, *id)),
        _ => None,
    }
}

impl Heap {
    /// The prototype recorded for a value without a prototype slot.
    pub fn exotic_prototype(&self, value: &Value) -> Option<usize> {
        self.exotic_prototypes.get(&exotic_key(value)?).copied().or_else(|| self.weak_prototype(value))
    }

    /// Whether the value is a `WeakMap` or `WeakSet`.
    pub fn is_weak_collection(&self, value: &Value) -> bool {
        match value {
            Value::Map(id) => self.map_table(*id).is_some_and(|table| table.weak),
            Value::Set(id) => self.set_table(*id).is_some_and(|table| table.weak),
            _ => false,
        }
    }

    fn weak_prototype(&self, value: &Value) -> Option<usize> {
        if !self.is_weak_collection(value) {
            return None;
        }
        let constructor = self.intrinsic(if matches!(value, Value::Map(_)) { "WeakMap" } else { "WeakSet" }).as_object_id()?;
        self.get_prop(constructor, "prototype").as_object_id()
    }

    /// The prototype a value was created with, when it has its own.
    pub fn explicit_prototype(&self, value: &Value) -> Option<usize> {
        match value {
            Value::Object(id) => self.get_proto(*id),
            other => self.exotic_prototype(other),
        }
    }

    /// The new `this` after `super(...)` returned `result` in a constructor
    /// whose `this` was `current`. A result that is an object or a
    /// builtin-backed value takes over the prototype `current` was created
    /// with, so instances keep `new.target.prototype`.
    pub(crate) fn bind_super_result(&mut self, current: &Value, result: Value) -> Value {
        match &result {
            Value::Object(id) if current.as_object_id() == Some(*id) => return result,
            Value::Object(_)
            | Value::Array(_)
            | Value::Map(_)
            | Value::Set(_)
            | Value::Date(_)
            | Value::Promise(_) => {}
            // A function keeps a prototype its maker gave it (callable instances do).
            Value::Function(_) | Value::DynamicFunction(_) | Value::BoundFunction(_) => {
                let shared = match self.intrinsic("Function") {
                    Value::Object(function) => self.get_prop(function, "prototype").as_object_id(),
                    _ => None,
                };
                if let Some(holder) = self.function_holder(&result)
                    && self.get_proto(holder).is_none_or(|proto| Some(proto) == shared)
                    && let Some(proto) = self.explicit_prototype(current)
                {
                    self.set_prototype(holder, Some(proto));
                }
                return result;
            }
            _ => return current.clone(),
        }
        if let Some(proto) = self.explicit_prototype(current) {
            match &result {
                Value::Object(id) => self.set_prototype(*id, Some(proto)),
                other => {
                    if let Some(key) = exotic_key(other) {
                        self.exotic_prototypes.insert(key, proto);
                        if let Some(&own) = self.exotic_objects.get(&key) {
                            self.set_prototype(own, Some(proto));
                        }
                    }
                }
            }
        }
        result
    }
}

impl Heap {
    /// The object holding the own properties a script put on a Map, Set,
    /// Date, Promise or generator, if it has any. Arrays keep their own.
    pub fn exotic_object(&self, value: &Value) -> Option<usize> {
        if let Value::BoundFunction(bound) = value {
            return Some(bound.object);
        }
        if self.exotic_objects.is_empty() || matches!(value, Value::Array(_)) {
            return None;
        }
        self.exotic_objects.get(&exotic_key(value)?).copied()
    }

    /// The same object, made now if needed.
    pub fn exotic_object_mut(&mut self, value: &Value) -> Option<usize> {
        if let Value::BoundFunction(bound) = value {
            return Some(bound.object);
        }
        if matches!(value, Value::Array(_)) {
            return None;
        }
        let key = exotic_key(value)?;
        if let Some(&id) = self.exotic_objects.get(&key) {
            return Some(id);
        }
        let prototype = self.exotic_prototypes.get(&key).copied();
        let id = self.alloc_object_with_prototype(prototype);
        self.exotic_objects.insert(key, id);
        Some(id)
    }

    /// Whether a script put `key` on the value itself.
    pub fn exotic_has_own(&self, value: &Value, key: &str) -> bool {
        self.exotic_object(value).is_some_and(|id| self.object_has_own_property(id, key))
    }

    /// Whether a store to `key` on `value` may happen. Builtin constructors
    /// never take one; a bound function's own properties follow their attributes.
    pub fn exotic_store_allowed(&self, value: &Value, key: &str) -> bool {
        match value {
            Value::Builtin(_) => false,
            Value::BoundFunction(bound) => self.assignment_allowed(bound.object, key),
            _ => true,
        }
    }

    pub fn set_exotic_prop(&mut self, value: &Value, key: &str, new: Value) {
        if !self.exotic_store_allowed(value, key) {
            return;
        }
        if let Some(id) = self.exotic_object_mut(value) {
            self.set_prop(id, key, new);
        }
    }
}

impl Heap {
    /// Gives `to` the prototype `from` has when `from` is a subclass instance
    /// (approximates `this.constructor[Symbol.species]` for derived promises).
    pub(crate) fn inherit_exotic_prototype(&mut self, from: &Value, to: &Value) {
        if let (Some(proto), Some(key)) = (self.exotic_prototype(from), exotic_key(to)) {
            self.exotic_prototypes.insert(key, proto);
        }
    }
}
