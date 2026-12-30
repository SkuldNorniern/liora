use super::{Heap, b, place};
use crate::runtime::Value;
use crate::runtime::builtins::internal;

const INDEX_NAMES: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];

impl Heap {
    pub fn is_html_dda_object(&self, object_id: usize) -> bool {
        self.is_html_dda_object_id == Some(object_id)
    }

    pub fn typed_array_constructor_value(&self) -> Value {
        self.realm.typed_array_constructor_id
            .map(Value::Object)
            .unwrap_or(Value::Undefined)
    }

    pub fn array_buffer_prototype_value(&self) -> Value {
        self.realm.array_buffer_prototype_id
            .map(Value::Object)
            .unwrap_or(Value::Undefined)
    }

    /// The prototype of a kind of built-in iterator, if bootstrap has made it.
    pub(crate) fn iterator_prototype(&self, kind: crate::runtime::builtins::iterator::IteratorKind) -> Option<usize> {
        self.realm.iterator_prototypes[kind as usize]
    }

    pub fn array_prototype_value(&self) -> Value {
        self.array_prototype_id
            .map(Value::Object)
            .unwrap_or(Value::Undefined)
    }

    pub fn typed_array_prototype_value(&self) -> Value {
        self.realm.typed_array_prototype_id
            .map(Value::Object)
            .unwrap_or(Value::Undefined)
    }

    pub fn get_global(&self, name: &str) -> Value {
        self.get_prop(self.realm.global_object_id, name)
    }

    /// `String.prototype`: `String.prototype` itself can never be replaced.
    #[inline(always)]
    pub(crate) fn string_prototype(&self) -> Option<usize> {
        if self.realm.string_prototype_id.get().is_none()
            && let Value::Object(constructor) = self.intrinsic("String")
            && let Value::Object(prototype) = self.get_prop(constructor, "prototype")
        {
            self.realm.string_prototype_id.set(Some(prototype));
        }
        self.realm.string_prototype_id.get()
    }

    pub fn global_object(&self) -> usize {
        self.realm.global_object_id
    }

    /// Bytes charged for one object, array, accessor, property and element.
    pub(crate) const OBJECT_BYTES: usize = 160;
    pub(crate) const PROP_BYTES: usize = 96;
    pub(crate) const ELEMENT_BYTES: usize = 32;
    pub(crate) const ACCESSOR_BYTES: usize = 96;
    /// A closure's captured variable cell, and each capture record it keeps.
    pub(crate) const CAPTURE_CELL_BYTES: usize = 64;
    pub(crate) const CAPTURE_BYTES: usize = 8;
    pub(crate) const PROMISE_BYTES: usize = 160;
    /// A generator's or async function's saved frame, without its values.
    pub(crate) const GENERATOR_BYTES: usize = 1024;

    /// Adds `bytes` to the approximate allocation count.
    #[inline]
    pub(crate) fn charge(&mut self, bytes: usize) {
        self.mem_bytes = self.mem_bytes.saturating_add(bytes);
    }

    /// The string data a value holds, counted against the limit.
    #[inline]
    pub(crate) fn value_bytes(value: &Value) -> usize {
        match value {
            Value::String(text) => text.len(),
            _ => 0,
        }
    }

    /// Approximate bytes allocated so far.
    pub fn allocated_bytes(&self) -> usize {
        self.mem_bytes
    }

    /// Whether the heap passed its limit (scripts get one catchable RangeError).
    #[inline]
    pub fn over_limit(&self) -> bool {
        self.max_bytes.is_some_and(|max| self.mem_bytes > max)
    }

    /// Whether the heap passed its limit by 10%: the run is then terminated.
    #[inline]
    pub fn over_hard_limit(&self) -> bool {
        self.max_bytes.is_some_and(|max| self.mem_bytes > max + max / 10)
    }

    /// True once, the first time the limit is passed.
    pub(crate) fn take_oom_signal(&mut self) -> bool {
        if self.over_limit() && !self.oom_signalled {
            self.oom_signalled = true;
            return true;
        }
        false
    }

    /// An ordinary object, inheriting `Object.prototype` (once it exists).
    pub fn alloc_object(&mut self) -> usize {
        self.alloc_object_with_prototype(self.realm.object_prototype_id)
    }

    /// An object with no prototype (`Object.create(null)`, internal records).
    pub fn alloc_bare_object(&mut self) -> usize {
        self.alloc_object_with_prototype(None)
    }

    pub fn alloc_arguments_object(&mut self, args: &[Value], callee: Option<Value>, strict: bool) -> usize {
        let id = self.alloc_object_with_prototype(self.realm.object_prototype_id);
        self.charge((args.len() + 4) * Self::PROP_BYTES + args.iter().map(Self::value_bytes).sum::<usize>());
        let callee = callee.filter(|_| !strict);
        let kind = args.len() * 2 + usize::from(callee.is_some());
        let mut values = Vec::with_capacity(args.len() + 4);
        values.extend_from_slice(args);
        let unmapped = if args.len() >= 30 { 0 } else { ((1i32 << 30) - 1) & !((1i32 << args.len()) - 1) };
        values.extend([Value::Int(args.len() as i32), Value::Int(unmapped), Value::Builtin(array_values_id() | self.realm_tag())]);
        values.extend(callee);
        let props = match self.realm.arguments_keys.get(kind) {
            Some(Some(known)) => known.with_values(values),
            slot => {
                let props = arguments_props(args.len(), values);
                if slot.is_some() && props.is_shared() {
                    self.realm.arguments_keys[kind] = Some(props.with_values(Vec::new()));
                }
                props
            }
        };
        // The object is new: nothing remembers a lookup on it, so its properties are set directly.
        if let Some(object) = self.objects.get_mut(id) {
            object.props = props;
        }
        if strict {
            // A strict function's `arguments.callee` throws on access.
            let thrower = Value::Builtin(b("Arguments", "throwTypeError") | self.realm_tag());
            self.define_js_accessor(id, internal::ARGUMENTS_CALLEE_PROPERTY, Some(thrower.clone()), Some(thrower));
            self.set_own_property_attrs(id, internal::ARGUMENTS_CALLEE_PROPERTY, 0);
        }
        id
    }

    /// What an unchanged `arguments` object holds.
    pub(crate) fn arguments_values(&self, object_id: usize) -> Option<Vec<Value>> {
        let props = &self.objects.get(object_id)?.props;
        let (marker, _) = props.find(internal::ARGUMENTS_OBJECT_MARKER)?;
        let (length, _) = props.find(internal::ARGUMENTS_LENGTH_PROPERTY)?;
        let Some(&Value::Int(count)) = props.at(length) else { return None };
        // The indices come first, in order, and the length and the marker after them.
        let intact = usize::try_from(count) == Ok(length) && marker == length + 1;
        intact.then(|| (0..length).filter_map(|at| props.at(at).cloned()).collect())
    }

    pub fn alloc_proxy_object(&mut self, target: Value, handler: Value) -> usize {
        let proxy_object_id = self.alloc_object();
        self.set_prop(
            proxy_object_id,
            internal::PROXY_OBJECT_MARKER,
            Value::Bool(true),
        );
        self.any_proxy = true;
        if let Some(object) = self.objects.get_mut(proxy_object_id) {
            object.proxy = true;
        }
        self.set_prop(proxy_object_id, internal::PROXY_TARGET_VALUE, target);
        self.set_prop(proxy_object_id, internal::PROXY_HANDLER_VALUE, handler);
        proxy_object_id
    }

    pub fn is_proxy_object(&self, object_id: usize) -> bool {
        self.objects.get(object_id).is_some_and(|object| object.proxy)
    }

    pub fn proxy_target_value(&self, proxy_object_id: usize) -> Option<Value> {
        if !self.is_proxy_object(proxy_object_id) {
            return None;
        }
        let value = self.get_prop(proxy_object_id, internal::PROXY_TARGET_VALUE);
        if matches!(value, Value::Undefined) {
            None
        } else {
            Some(value)
        }
    }

    pub fn proxy_handler_value(&self, proxy_object_id: usize) -> Option<Value> {
        if !self.is_proxy_object(proxy_object_id) {
            return None;
        }
        let value = self.get_prop(proxy_object_id, internal::PROXY_HANDLER_VALUE);
        if matches!(value, Value::Undefined) {
            None
        } else {
            Some(value)
        }
    }

    pub fn alloc_regexp(&mut self) -> usize {
        self.alloc_object_with_prototype(self.realm.regexp_prototype_id)
    }

    pub fn alloc_object_with_prototype(&mut self, prototype: Option<usize>) -> usize {
        self.charge(Self::OBJECT_BYTES);
        let object = super::HeapObject { props: super::property_map::PropertyMap::new(), prototype: super::Parent::new(prototype), extensible: true, on_chain: Default::default(), host_names: false, proxy: false };
        self.note_proxy_prototype(prototype);
        match self.released.pop() {
            Some(id) => {
                self.objects[id] = object;
                id
            }
            None => place(&mut self.objects, &mut self.free.objects, object),
        }
    }

    /// Whether reading `key` of the object finds nothing, and runs no script to find out.
    pub(crate) fn lacks_on_chain(&self, object_id: usize, key: &str) -> bool {
        let mut at = Some(object_id);
        while let Some(id) = at {
            let Some(object) = self.objects.get(id) else { return false };
            if object.proxy || object.host_names || self.object_has_own_property(id, key) {
                return false;
            }
            at = object.prototype.id();
        }
        true
    }

    /// Gives the slot of an object back before the next collection. Only for an object no value
    /// refers to any more, and which nothing was cached about: it has no properties of its own.
    pub(crate) fn release_object(&mut self, id: usize) {
        let Some(object) = self.objects.get_mut(id) else { return };
        if !object.props.is_empty() || object.proxy || object.host_names {
            return;
        }
        *object = super::HeapObject { props: super::property_map::PropertyMap::new(), prototype: super::Parent::default(), extensible: true, on_chain: Default::default(), host_names: false, proxy: false };
        self.mem_bytes = self.mem_bytes.saturating_sub(Self::OBJECT_BYTES);
        self.released.push(id);
    }

    #[inline]
    fn note_proxy_prototype(&mut self, prototype: Option<usize>) {
        if self.any_proxy && !self.proxy_prototypes && prototype.is_some_and(|id| self.is_proxy_object(id)) {
            self.proxy_prototypes = true;
        }
    }

    /// Whether any object has been given a proxy as its prototype.
    pub(crate) fn has_proxy_prototypes(&self) -> bool {
        self.proxy_prototypes
    }

    /// The proxy that `object_id` inherits `key` from: the first on its prototype chain, when
    /// nothing before it has the property.
    pub(crate) fn inherited_proxy(&self, object_id: usize, key: &str) -> Option<usize> {
        if !self.proxy_prototypes {
            return None;
        }
        let mut at = object_id;
        loop {
            if self.object_has_own_property(at, key) {
                return None;
            }
            at = self.get_proto(at)?;
            if self.is_proxy_object(at) {
                return Some(at);
            }
        }
    }

    /// The proxy that a primitive inherits `key` from, through its wrapper prototype.
    pub(crate) fn primitive_inherited_proxy(&self, value: &Value, key: &str) -> Option<usize> {
        if !self.proxy_prototypes {
            return None;
        }
        if let Value::String(text) = value
            && (key == "length" || key.parse::<usize>().is_ok_and(|index| index < text.units()))
        {
            return None;
        }
        self.inherited_proxy(self.primitive_prototype(value)?, key)
    }

    /// Asks the host (`HostHooks::named`) for each property that `object_id` lacks.
    pub fn ask_host_for_names(&mut self, object_id: usize) {
        self.reshaped(object_id);
        if let Some(object) = self.objects.get_mut(object_id) {
            object.host_names = true;
        }
    }

    pub(crate) fn forget_host_names(&mut self, object_id: usize) {
        if let Some(object) = self.objects.get_mut(object_id) {
            object.host_names = false;
        }
    }

    /// Makes `Temporal` what it names once a script mentions it.
    pub(crate) fn note_source(&mut self, text: &str) {
        if self.realm.temporal.pending && text.contains("Temporal") {
            crate::runtime::builtins::temporal::realize(self);
        }
    }

    /// Whether the host is to say what `key` is on `object_id`.
    pub(crate) fn is_host_named(&self, object_id: usize, key: &str) -> bool {
        self.objects.get(object_id).is_some_and(|object| object.host_names) && !self.object_has_property(object_id, key)
    }

    pub fn get_proto(&self, object_id: usize) -> Option<usize> {
        self.objects
            .get(object_id)
            .and_then(|object| object.prototype.id())
    }

    pub fn set_prototype(&mut self, object_id: usize, prototype: Option<usize>) {
        self.touch_all_props();
        if self.objects.get(object_id).is_none() {
            return;
        }
        if let Some(mut current_prototype_id) = prototype {
            let mut traversed = 0usize;
            while traversed <= self.objects.len() {
                if current_prototype_id == object_id {
                    return;
                }
                let Some(next_prototype_id) = self.get_proto(current_prototype_id) else {
                    break;
                };
                current_prototype_id = next_prototype_id;
                traversed += 1;
            }
        }
        self.reshaped(object_id);
        self.note_proxy_prototype(prototype);
        if let Some(object) = self.objects.get_mut(object_id) {
            object.prototype = super::Parent::new(prototype);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_prototype_rejects_cycle() {
        let mut heap = Heap::new();
        let object_a = heap.alloc_bare_object();
        let object_b = heap.alloc_bare_object();

        heap.set_prototype(object_a, Some(object_b));
        assert_eq!(heap.get_proto(object_a), Some(object_b));

        heap.set_prototype(object_b, Some(object_a));
        assert_eq!(heap.get_proto(object_b), None);
    }
}

fn array_values_id() -> u32 {
    static ID: std::sync::LazyLock<u32> = std::sync::LazyLock::new(|| b("Array", "values"));
    *ID
}

/// The properties of an `arguments` object: `count` values, their number, the marker,
/// `arguments[Symbol.iterator]` (`Array.prototype.values`) and, unless strict, the callee.
fn arguments_props(count: usize, values: Vec<Value>) -> super::property_map::PropertyMap {
    use super::property_map::{PropertyMap, attr};
    let mut props = PropertyMap::new();
    for (index, value) in values.into_iter().enumerate() {
        let (name, attrs) = match index.checked_sub(count) {
            None => {
                match INDEX_NAMES.get(index) {
                    Some(name) => props.insert(name, value),
                    None => props.insert(&index.to_string(), value),
                };
                continue;
            }
            Some(0) => (internal::ARGUMENTS_LENGTH_PROPERTY, attr::DEFAULT),
            Some(1) => (internal::ARGUMENTS_OBJECT_MARKER, attr::DEFAULT),
            Some(2) => ("Symbol.iterator", attr::HIDDEN),
            Some(_) => (internal::ARGUMENTS_CALLEE_PROPERTY, attr::HIDDEN),
        };
        props.insert_with_attrs(name, value, attrs);
    }
    props
}
