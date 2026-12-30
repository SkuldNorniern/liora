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
        self.exotic_prototypes.get(&exotic_key(value)?).copied().or_else(|| match value {
            Value::Generator(id) => self.generator_prototype(*id),
            _ => self.weak_prototype(value),
        })
    }

    /// Whether the value has properties or a prototype of its own.
    pub(crate) fn is_exotic(&self, value: &Value) -> bool {
        exotic_key(value).is_some_and(|key| self.exotic_prototypes.contains_key(&key)) || self.exotic_object(value).is_some()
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
        self.prototype_of(0, if matches!(value, Value::Map(_)) { "WeakMap" } else { "WeakSet" })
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
                let shared = self.maker_prototype(&result);
                if let Some(holder) = self.function_holder(&result)
                    && self.get_proto(holder).is_none_or(|proto| Some(proto) == shared)
                    && let Some(proto) = self.explicit_prototype(current)
                {
                    self.set_prototype(holder, Some(proto));
                }
                return result;
            }
            Value::String(_) | Value::Number(_) | Value::Int(_) | Value::Bool(_) => {
                if let Value::Object(id) = current {
                    self.install_wrapped_primitive(*id, result.clone());
                }
                return current.clone();
            }
            _ => return current.clone(),
        }
        if let Some(proto) = self.explicit_prototype(current) {
            match &result {
                Value::Object(id) => self.set_prototype(*id, Some(proto)),
                other => {
                    if let Some(key) = exotic_key(other) {
                        self.odd_receivers |= u64::from(key.0 != 0);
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
        self.odd_receivers |= u64::from(key.0 != 0);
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
            Value::Map(_) | Value::Set(_) | Value::Date(_) | Value::Promise(_) | Value::Generator(_) => self.exotic_object(value).is_none_or(|holder| self.assignment_allowed(holder, key)),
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
    /// The object id `value` has on a prototype chain. An array gets a stand-in
    /// there: reads that reach it look into the array.
    pub fn chain_object(&mut self, value: &Value) -> Option<usize> {
        match value {
            Value::Object(id) => Some(*id),
            Value::Array(array) => {
                if let Some(&id) = self.exotic_objects.get(&(0, *array)) {
                    return Some(id);
                }
                let prototype = self.exotic_prototype(value).or(self.array_prototype_id);
                let id = self.alloc_object_with_prototype(prototype);
                self.exotic_objects.insert((0, *array), id);
                self.array_standins.insert(id, *array);
                self.touch_all_props();
                Some(id)
            }
            Value::Function(_) | Value::DynamicFunction(_) => self.function_holder(value),
            Value::BoundFunction(bound) => Some(bound.object),
            _ => None,
        }
    }

    /// A list of the embedder's, such as a NodeList: elements like an array's,
    /// but no array to scripts, inheriting from `prototype`.
    pub fn alloc_list(&mut self, prototype: usize) -> usize {
        if !self.list_prototypes.contains(&prototype) {
            self.list_prototypes.push(prototype);
        }
        let array = self.alloc_array();
        self.exotic_prototypes.insert((0, array), prototype);
        array
    }

    /// Whether an array value is an embedder's list.
    #[inline]
    pub fn is_list(&self, array: usize) -> bool {
        !self.list_prototypes.is_empty() && self.exotic_prototypes.get(&(0, array)).is_some_and(|proto| self.list_prototypes.contains(proto))
    }

    /// An array's stand-in, when it has one.
    pub fn known_chain_object(&self, value: &Value) -> Option<usize> {
        self.exotic_objects.get(&exotic_key(value)?).copied()
    }

    /// Where a store to `key` on `value` looks for a setter.
    #[inline]
    pub fn setter_holder(&self, value: &Value, key: &str) -> Option<usize> {
        if let Value::Object(id) = value
            && self.typed_views.contains_key(id)
            && super::buffers::numeric_key(key).is_some()
        {
            return None;
        }
        let Value::Array(id) = value else { return self.property_holder(value).or_else(|| self.primitive_prototype(value)) };
        if let Some(holder) = self.array_accessor_holder(*id)
            && self.own_js_accessor(holder, key).is_some()
        {
            return Some(holder);
        }
        if key == "length" || key.as_bytes().first().is_some_and(u8::is_ascii_digit) || self.array_has_own_property(*id, key) {
            return None;
        }
        self.exotic_prototype(value).or(self.array_prototype_id)
    }

    pub(crate) fn built_in_prototype(&self, value: &Value) -> Option<usize> {
        let name = match value {
            Value::Date(_) => "Date",
            Value::Promise(_) => "Promise",
            Value::Map(_) if self.is_weak_collection(value) => "WeakMap",
            Value::Set(_) if self.is_weak_collection(value) => "WeakSet",
            Value::Map(_) => "Map",
            Value::Set(_) => "Set",
            _ => return None,
        };
        match self.intrinsic(name) {
            Value::Object(ctor) => match self.get_prop(ctor, "prototype") {
                Value::Object(proto) => Some(proto),
                _ => None,
            },
            _ => None,
        }
    }

    /// The prototype a primitive reads and writes through.
    pub(crate) fn primitive_prototype(&self, value: &Value) -> Option<usize> {
        let wrapper = match value {
            Value::String(_) => "String",
            Value::Number(_) | Value::Int(_) => "Number",
            Value::Bool(_) => "Boolean",
            Value::Symbol(_) => "Symbol",
            Value::BigInt(_) => "BigInt",
            _ => return None,
        };
        match self.intrinsic(wrapper) {
            Value::Object(ctor) => match self.get_prop(ctor, "prototype") {
                Value::Object(proto) => Some(proto),
                _ => None,
            },
            _ => None,
        }
    }

    /// The array `object_id` stands in for.
    #[inline]
    pub(crate) fn standin_array(&self, object_id: usize) -> Option<usize> {
        if self.array_standins.is_empty() { None } else { self.array_standins.get(&object_id).copied() }
    }

    /// Whether a read of `key` may come from an array on a prototype chain,
    /// whose elements and length change without a trace.
    pub(crate) fn may_read_standin(&self, key: &str) -> bool {
        !self.array_standins.is_empty() && (key == "length" || key.as_bytes().first().is_some_and(u8::is_ascii_digit))
    }

    /// The value an id on a prototype chain belongs to.
    pub fn chain_value(&self, object_id: usize) -> Value {
        match self.standin_array(object_id) {
            Some(array) => Value::Array(array),
            None => Value::Object(object_id),
        }
    }

    /// Changes the prototype of a value without a prototype slot.
    pub fn set_exotic_prototype(&mut self, value: &Value, prototype: usize) -> bool {
        let Some(key) = exotic_key(value) else { return false };
        self.touch_all_props();
        if let Some(&own) = self.exotic_objects.get(&key) {
            self.set_prototype(own, Some(prototype));
            if self.get_proto(own) != Some(prototype) {
                return false;
            }
        }
        self.odd_receivers |= u64::from(key.0 != 0);
        self.exotic_prototypes.insert(key, prototype);
        true
    }

    /// Gives `to` the prototype `from` has when `from` is a subclass instance
    /// (approximates `this.constructor[Symbol.species]` for derived promises).
    pub(crate) fn inherit_exotic_prototype(&mut self, from: &Value, to: &Value) {
        if let Value::Array(_) = to {
            // An array whose constructor is still `Array` makes plain arrays.
            let made_by = |heap: &Self, proto: usize| heap.get_prop(proto, "constructor");
            let Value::Object(plain) = self.array_prototype_value() else { return };
            match (from, self.exotic_prototype(from)) {
                (Value::Array(id), Some(proto)) if !self.is_list(*id) && made_by(self, proto) != made_by(self, plain) => {}
                _ => return,
            }
        }
        if let (Some(proto), Some(key)) = (self.exotic_prototype(from), exotic_key(to)) {
            self.odd_receivers |= u64::from(key.0 != 0);
            self.exotic_prototypes.insert(key, proto);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn changed_prototype_methods_reach_built_in_values() {
        let result = crate::driver::Driver::run(
            "function main() { var m = new Map([[1, 2]]), d = new Date(5), ok = 1; for (var i = 0; i < 5; i++) if (m.get(1) !== 2 || (5).toFixed(1) !== '5.0') ok = 0; var get = Map.prototype.get; Map.prototype.get = function (k) { return 'p' + get.call(this, k); }; if (m.get(1) !== 'p2') ok = 0; delete Map.prototype.get; if (m.get !== undefined) ok = 0; Object.defineProperty(Date.prototype, 'own', { get() { return this === d; } }); return d.own ? ok : 0; }",
        )
        .expect("run");
        assert_eq!(result, 1);
    }
}
