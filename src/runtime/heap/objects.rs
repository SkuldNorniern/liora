use crate::runtime::JsStr;
use super::{Heap, HostAccessor};
use crate::runtime::Value;
use crate::runtime::builtins::internal;

/// What one place in compiled code remembers of the objects it makes: one with their keys, and what
/// those are charged with.
#[derive(Default)]
pub(crate) struct Form {
    props: Option<super::property_map::PropertyMap>,
    bytes: usize,
}

impl Heap {
    /// Allocate a synchronous, non-constructible host function. The binding is
    /// private heap metadata: scripts cannot forge it by copying properties.
    pub fn alloc_host_function(&mut self, binding: u32, name: &str, length: u16) -> Value {
        let id = self.alloc_object();
        self.host_functions.insert(id, binding);
        // A host function is a function: it inherits from Function.prototype.
        if let Value::Object(function) = self.intrinsic("Function") {
            if let Value::Object(proto) = self.get_prop(function, "prototype") {
                self.set_prototype(id, Some(proto));
            }
        }
        self.set_prop(id, "name", Value::String(name.into()));
        self.set_prop(id, "length", Value::Int(i32::from(length)));
        for key in ["call", "apply", "bind", "toString"] {
            self.set_prop(id, key, Value::Builtin(super::b("Function", key)));
        }
        Value::Object(id)
    }

    /// Makes `key` on `object_id` an accessor served by the embedder: reads
    /// call `get` with no arguments and writes call `set` with the value,
    /// both through `HostHooks::call` with the reading object as `this`.
    /// Objects inheriting from `object_id` see it too. A missing setter
    /// ignores writes, as for a getter-only accessor in sloppy code.
    pub fn define_host_accessor(&mut self, object_id: usize, key: &str, get: Option<u32>, set: Option<u32>) {
        self.touch_prop_key(key);
        self.keep_apart(object_id);
        self.host_accessors
            .entry(object_id)
            .or_default()
            .insert(key.to_string(), HostAccessor { get, set });
    }

    /// The embedder accessor for `key` on `object_id` or its prototypes.
    #[inline]
    pub fn host_accessor(&self, object_id: usize, key: &str) -> Option<HostAccessor> {
        if self.host_accessors.is_empty() {
            return None;
        }
        let mut current = Some(object_id);
        while let Some(id) = current {
            if let Some(accessor) = self.host_accessors.get(&id).and_then(|keys| keys.get(key)) {
                return (!self.has_own_before(&self.js_accessors, object_id, id, |keys| keys.contains_key(key))).then_some(*accessor);
            }
            let object = self.objects.get(id)?;
            if object.props.contains_key(key) {
                return None;
            }
            current = object.prototype.id();
        }
        None
    }

    /// Whether an object on the prototype chain from `first` up to, not
    /// including, `last` has an entry in `table` that `holds` accepts.
    fn has_own_before<T>(&self, table: &crate::fast_hash::HashMap<usize, T>, first: usize, last: usize, holds: impl Fn(&T) -> bool) -> bool {
        let mut current = Some(first);
        while let Some(id) = current.filter(|id| *id != last) {
            if table.get(&id).is_some_and(&holds) {
                return true;
            }
            current = self.objects.get(id).and_then(|object| object.prototype.id());
        }
        false
    }

    /// The getter and setter functions behind a host accessor.
    fn host_accessor_functions(&mut self, host: HostAccessor, key: &str) -> (Value, Value) {
        let get = host.get.map_or(Value::Undefined, |binding| self.alloc_host_function(binding, &format!("get {key}"), 0));
        let set = host.set.map_or(Value::Undefined, |binding| self.alloc_host_function(binding, &format!("set {key}"), 1));
        (get, set)
    }

    /// The host getter a read of `key` on `object_id` finds, as a function.
    pub fn host_getter(&mut self, object_id: usize, key: &str) -> Option<Value> {
        let host = self.host_accessor(object_id, key)?;
        Some(self.host_accessor_functions(HostAccessor { get: host.get, set: None }, key).0)
    }

    /// The host setter a write of `key` on `object_id` finds, as a function.
    pub fn host_setter(&mut self, object_id: usize, key: &str) -> Option<Value> {
        let host = self.host_accessor(object_id, key)?;
        Some(self.host_accessor_functions(HostAccessor { get: None, set: host.set }, key).1)
    }

    /// Turns an own host accessor into a script accessor, so it can be redefined.
    pub fn release_host_accessor(&mut self, object_id: usize, key: &str) {
        if self.own_host_accessor(object_id, key).is_some() {
            self.define_js_accessor(object_id, key, None, None);
        }
    }

    /// Ends what is remembered of an object's kind: its accessors are not among its keys.
    fn keep_apart(&mut self, object_id: usize) {
        self.reshaped(object_id);
        if let Some(object) = self.objects.get_mut(object_id) {
            object.props.keep_apart();
        }
    }

    fn take_host_accessor(&mut self, object_id: usize, key: &str) -> Option<HostAccessor> {
        self.host_accessors.get_mut(&object_id).and_then(|keys| keys.remove(key))
    }

    /// Makes `key` on `object_id` an accessor property. A `None` half keeps
    /// what was defined before, so a getter and a setter can come separately.
    pub fn define_js_accessor(&mut self, object_id: usize, key: &str, mut get: Option<Value>, mut set: Option<Value>) {
        self.touch_prop_key(key);
        if let Some(host) = self.take_host_accessor(object_id, key) {
            let (host_get, host_set) = self.host_accessor_functions(host, key);
            get = get.or(Some(host_get));
            set = set.or(Some(host_set));
        }
        self.charge(Self::ACCESSOR_BYTES + Self::PROP_BYTES + key.len());
        let (word, bit) = accessor_name_bit(key);
        self.accessor_names[word] |= bit;
        let held = self.objects.get_mut(object_id).and_then(|object| {
            let index = object.props.index_of(key)?;
            object.props.remove(key);
            Some(index)
        });
        self.keep_apart(object_id);
        let position = self.objects.get(object_id).map_or(0, |object| object.props.len());
        let accessors = self.js_accessors.entry(object_id).or_default();
        if let Some(index) = held {
            accessors.place_at_data(key, index);
            accessors.data_removed_at(index);
        }
        let entry = accessors.get_or_insert(key, position);
        if let Some(get) = get {
            entry.0 = get;
        }
        if let Some(set) = set {
            entry.1 = set;
        }
    }

    /// The script accessor for `key` on `object_id` or its prototypes,
    /// unless a data property of that name comes first.
    #[inline]
    pub fn js_accessor(&self, object_id: usize, key: &str) -> Option<(Value, Value)> {
        if self.js_accessors.is_empty() {
            return None;
        }
        let mut current = Some(object_id);
        while let Some(id) = current {
            if !self.typed_views.is_empty() && self.typed_views.contains_key(&id) && super::buffers::numeric_key(key).is_some() {
                return None;
            }
            if let Some(found) = self.js_accessors.get(&id).and_then(|keys| keys.get(key)) {
                return (!self.has_own_before(&self.host_accessors, object_id, id, |keys| keys.contains_key(key))).then(|| found.clone());
            }
            let object = self.objects.get(id)?;
            if object.props.contains_key(key) {
                return None;
            }
            current = object.prototype.id();
        }
        None
    }

    /// Whether `object_id` has an accessor of its own.
    pub(crate) fn has_own_accessors(&self, object_id: usize) -> bool {
        self.js_accessors.get(&object_id).is_some_and(|keys| !keys.is_empty()) || self.host_accessors.get(&object_id).is_some_and(|keys| !keys.is_empty())
    }

    /// The accessor defined on `object_id` itself.
    pub fn own_js_accessor(&self, object_id: usize, key: &str) -> Option<(Value, Value)> {
        self.js_accessors.get(&object_id).and_then(|keys| keys.get(key)).cloned()
    }

    /// The getter of the accessor a read of `key` on `object_id` finds along
    /// its prototype chain, if the first property found is an accessor.
    pub fn accessor_getter(&self, object_id: usize, key: &str) -> Option<Value> {
        let mut current = Some(object_id);
        let mut steps = 0usize;
        while let Some(id) = current {
            if !self.typed_views.is_empty() && self.typed_views.contains_key(&id) && super::buffers::numeric_key(key).is_some() {
                return None;
            }
            if let Some((getter, _)) = self.own_js_accessor(id, key) {
                crate::vm::profile::bump(crate::vm::profile::Counter::Accessor);
                return Some(getter);
            }
            if self.objects.get(id).is_some_and(|object| object.props.contains_key(key)) {
                return None;
            }
            steps += 1;
            if steps > self.objects.len() {
                return None;
            }
            current = self.get_proto(id);
        }
        None
    }

    /// Removes an own accessor; true if there was one.
    pub fn delete_js_accessor(&mut self, object_id: usize, key: &str) -> bool {
        self.touch_prop_key(key);
        if self.js_accessors.get(&object_id).is_some_and(|keys| keys.contains_key(key)) {
            self.keep_apart(object_id);
        }
        if let Some(attrs) = self.accessor_attrs.get_mut(&object_id) {
            attrs.remove(key);
        }
        self.js_accessors.get_mut(&object_id).is_some_and(|keys| keys.remove(key).is_some())
    }

    /// The attributes of an own property (see `property_map::attr`); an
    /// accessor's never include `WRITABLE`.
    pub fn own_property_attrs(&self, object_id: usize, key: &str) -> Option<u8> {
        use super::property_map::attr;
        if let Some(view) = self.typed_views.get(&object_id)
            && let Some(numeric) = super::buffers::numeric_key(key)
        {
            return self.typed_element_index(*view, numeric).map(|_| attr::WRITABLE | attr::ENUMERABLE | attr::CONFIGURABLE);
        }
        if self.js_accessors.get(&object_id).is_some_and(|keys| keys.contains_key(key)) {
            return Some(
                self.accessor_attrs
                    .get(&object_id)
                    .and_then(|attrs| attrs.get(key).copied())
                    .unwrap_or(attr::ENUMERABLE | attr::CONFIGURABLE),
            );
        }
        if self.own_host_accessor(object_id, key).is_some() {
            return Some(attr::ENUMERABLE | attr::CONFIGURABLE);
        }
        self.objects.get(object_id)?.props.attrs(key)
    }

    /// Changes an own property's attributes.
    pub fn set_own_property_attrs(&mut self, object_id: usize, key: &str, attrs: u8) {
        self.touch_prop_key(key);
        use super::property_map::attr;
        if self.js_accessors.get(&object_id).is_some_and(|keys| keys.contains_key(key)) {
            self.accessor_attrs.entry(object_id).or_default().insert(key.to_string(), attrs & !attr::WRITABLE);
        } else if let Some(object) = self.objects.get_mut(object_id) {
            object.props.set_attrs(key, attrs);
        }
        self.reshaped(object_id);
    }

    /// Defines an own data property with exactly these attributes.
    pub fn define_own_data(&mut self, object_id: usize, key: &str, value: Value, attrs: u8) {
        self.touch_prop_key(key);
        self.take_host_accessor(object_id, key);
        let position = self.js_accessors.get_mut(&object_id).and_then(|keys| keys.take_for_data(key));
        if position.is_some() {
            self.keep_apart(object_id);
        }
        self.delete_js_accessor(object_id, key);
        if let Some(object) = self.objects.get_mut(object_id) {
            match position {
                Some(at) => object.props.insert_at(at, key, value, attrs),
                None => object.props.insert_with_attrs(key, value, attrs),
            }
        }
        self.reshaped(object_id);
    }

    pub fn is_extensible(&self, object_id: usize) -> bool {
        self.objects.get(object_id).is_some_and(|object| object.extensible)
    }

    pub fn prevent_extensions(&mut self, object_id: usize) {
        if let Some(object) = self.objects.get_mut(object_id) {
            object.extensible = false;
        }
    }

    /// The primitive a wrapper object (`new String("a")`, `Object(1)`) holds.
    pub fn wrapped_primitive(&self, object_id: usize) -> Option<Value> {
        self.wrapped_primitives.get(&object_id).cloned()
    }

    /// Makes `object_id` a wrapper of `primitive`; a string wrapper gets its
    /// read-only `length` and index properties.
    pub fn install_wrapped_primitive(&mut self, object_id: usize, primitive: Value) {
        use super::property_map::attr;
        if let Value::String(text) = &primitive {
            let units = text.to_units();
            for (index, unit) in units.iter().enumerate() {
                let key = index.to_string();
                self.set_prop(object_id, &key, Value::String(JsStr::from_unit(*unit)));
                self.set_own_property_attrs(object_id, &key, attr::ENUMERABLE);
            }
            self.set_prop(object_id, "length", Value::Int(units.len() as i32));
            self.set_own_property_attrs(object_id, "length", 0);
        }
        self.wrapped_primitives.insert(object_id, primitive);
    }

    /// A new wrapper object for `primitive`, inheriting from its type's
    /// prototype (ToObject).
    pub fn wrap_primitive(&mut self, primitive: Value) -> usize {
        let constructor = match &primitive {
            Value::String(_) => "String",
            Value::Number(_) | Value::Int(_) => "Number",
            Value::Bool(_) => "Boolean",
            Value::Symbol(_) => "Symbol",
            Value::BigInt(_) => "BigInt",
            _ => "Object",
        };
        let prototype = match self.intrinsic(constructor) {
            Value::Object(ctor) => match self.get_prop(ctor, "prototype") {
                Value::Object(proto) => Some(proto),
                _ => None,
            },
            _ => None,
        };
        let id = self.alloc_object_with_prototype(prototype);
        self.install_wrapped_primitive(id, primitive);
        id
    }

    /// The own property keys, data and accessor.
    pub fn own_keys(&self, object_id: usize) -> Vec<String> {
        if let Some(view) = self.typed_views.get(&object_id) {
            let mut keys: Vec<String> = (0..self.typed_length(*view)).map(|i| i.to_string()).collect();
            keys.extend(self.own_keys_of_properties(object_id));
            return keys;
        }
        self.own_keys_of_properties(object_id)
    }

    fn own_keys_of_properties(&self, object_id: usize) -> Vec<String> {
        let host = self.host_accessors.get(&object_id);
        let accessors = self.js_accessors.get(&object_id);
        let Some(object) = self.objects.get(object_id) else { return Vec::new() };
        if host.is_none() && accessors.is_none() {
            return object.props.keys().map(str::to_string).collect();
        }
        let mut keys: Vec<String> = object.props.keys_by_creation().map(str::to_string).collect();
        // Membership through a set: a linear `contains` per accessor made this quadratic.
        let mut present: crate::fast_hash::HashSet<String> = keys.iter().cloned().collect();
        if let Some(host) = host {
            for key in host.keys() {
                if present.insert(key.clone()) {
                    keys.push(key.clone());
                }
            }
        }
        let Some(accessors) = accessors else { return keys };
        // Each accessor lands at its recorded position, shifted past the accessors
        // placed before it: one merge pass over the data keys.
        let base_len = keys.len();
        let mut base = keys.into_iter();
        let mut out = Vec::with_capacity(base_len + accessors.positioned().count());
        let mut inserted = 0usize;
        for (key, position) in accessors.positioned() {
            if present.contains(key) {
                continue;
            }
            let target = (position + inserted).min(base_len + inserted);
            while out.len() < target {
                match base.next() {
                    Some(data_key) => out.push(data_key),
                    None => break,
                }
            }
            out.push(key.clone());
            inserted += 1;
        }
        out.extend(base);
        index_keys_first(&mut out);
        out
    }

    /// Whether `obj[key] = v` may create or change a data property (an
    /// accessor's setter is handled before this): an own or inherited
    /// read-only data property, or a new key on a non-extensible object,
    /// refuses it.
    pub fn assignment_allowed(&self, object_id: usize, key: &str) -> bool {
        use super::property_map::attr;
        if self.typed_views.contains_key(&object_id) && super::buffers::numeric_key(key).is_some() {
            return true;
        }
        let mut current = Some(object_id);
        while let Some(id) = current {
            let Some(object) = self.objects.get(id) else { break };
            if let Some(attrs) = object.props.attrs(key) {
                return attrs & attr::WRITABLE != 0 && (id == object_id || self.is_extensible(object_id));
            }
            if self.js_accessors.get(&id).is_some_and(|keys| keys.contains_key(key)) {
                return true;
            }
            current = object.prototype.id();
        }
        self.is_extensible(object_id)
    }

    /// Whether `CreateDataProperty` may put `key` on the object: it may when the own property is
    /// writable or absent on an extensible object, whatever the prototypes hold.
    pub fn definition_allowed(&self, object_id: usize, key: &str) -> bool {
        use super::property_map::attr;
        match self.objects.get(object_id).and_then(|object| object.props.attrs(key)) {
            Some(attrs) => attrs & attr::WRITABLE != 0 || attrs & attr::CONFIGURABLE != 0,
            None => self.is_extensible(object_id),
        }
    }

    /// Whether an own property may be deleted.
    pub fn deletion_allowed(&self, object_id: usize, key: &str) -> bool {
        use super::property_map::attr;
        if let Some(view) = self.typed_views.get(&object_id)
            && let Some(numeric) = super::buffers::numeric_key(key)
        {
            return self.typed_element_index(*view, numeric).is_none();
        }
        self.own_property_attrs(object_id, key).is_none_or(|attrs| attrs & attr::CONFIGURABLE != 0)
    }

    /// Marks built-in methods and `constructor` links non-enumerable, as
    /// the standard defines them; called once the global objects exist.
    pub(crate) fn hide_builtin_methods(&mut self) {
        self.touch_all_props();
        self.chain_epoch += 1;
        use super::property_map::attr;
        for object in &mut self.objects[self.realm.first_object..] {
            let keys: Vec<String> = object
                .props
                .iter()
                .filter(|(key, value)| (matches!(value, Value::Builtin(_)) || *key == "constructor") && object.props.attrs(key) == Some(attr::DEFAULT))
                .map(|(key, _)| key.to_string())
                .collect();
            for key in keys {
                object.props.set_attrs(&key, attr::HIDDEN);
            }
        }
    }

    /// `Object.freeze` (`frozen`) or `Object.seal`: no new properties, none
    /// configurable, and when frozen none writable.
    pub fn seal_object(&mut self, object_id: usize, frozen: bool) {
        self.touch_all_props();
        self.reshaped(object_id);
        use super::property_map::attr;
        let accessor_keys: Vec<String> = self.js_accessors.get(&object_id).map(|k| k.keys().cloned().collect()).unwrap_or_default();
        for key in accessor_keys {
            let attrs = self.own_property_attrs(object_id, &key).unwrap_or(0);
            self.set_own_property_attrs(object_id, &key, attrs & !attr::CONFIGURABLE);
        }
        if let Some(object) = self.objects.get_mut(object_id) {
            object.extensible = false;
            object.props.update_attrs(|_, attrs| {
                let attrs = attrs & !attr::CONFIGURABLE;
                if frozen { attrs & !attr::WRITABLE } else { attrs }
            });
        }
    }

    /// `Object.isFrozen` / `Object.isSealed`.
    pub fn is_sealed_object(&self, object_id: usize, frozen: bool) -> bool {
        use super::property_map::attr;
        if self.is_extensible(object_id) {
            return false;
        }
        let accessors_sealed = self
            .js_accessors
            .get(&object_id)
            .is_none_or(|keys| keys.keys().all(|key| self.own_property_attrs(object_id, key).is_some_and(|a| a & attr::CONFIGURABLE == 0)));
        accessors_sealed
            && self.objects.get(object_id).is_some_and(|object| {
                object.props.iter_with_attrs().all(|(key, _, attrs)| {
                    internal::is_internal_key(key) || (attrs & attr::CONFIGURABLE == 0 && (!frozen || attrs & attr::WRITABLE == 0))
                })
            })
    }

    /// Parks the continuation of a builtin that returns an invocation; the
    /// VM takes it when it performs that call.
    pub(crate) fn park_native_then(&mut self, mut link: crate::runtime::builtins::native_call::Link) {
        link.realm = self.realm.number;
        self.native_then = Some(crate::runtime::builtins::native_call::Parked(link));
    }

    pub(crate) fn take_native_then(&mut self) -> Option<crate::runtime::builtins::native_call::Link> {
        self.native_then.take().map(|parked| parked.0)
    }

    /// Returns the private binding only for a function allocated in this heap.
    pub fn host_function_binding(&self, id: usize) -> Option<u32> {
        self.host_functions.get(&id).copied()
    }

    #[inline(always)]
    pub fn get_prop(&self, object_id: usize, key: &str) -> Value {
        if !self.typed_views.is_empty()
            && let Some(view) = self.typed_views.get(&object_id)
        {
            match super::buffers::numeric_key(key) {
                Some(super::buffers::NumericKey::Index(index)) => return self.typed_get(*view, index),
                Some(super::buffers::NumericKey::Invalid) => return Value::Undefined,
                None => {}
            }
            if key == "length" && self.has_builtin_typed_length(object_id) {
                return super::buffers::int_or_number(self.typed_length(*view));
            }
        }
        if key == "__call__" && self.host_function_binding(object_id).is_some() {
            return Value::Builtin(super::b("Host", "call"));
        }
        let mut current_object_id = Some(object_id);
        while let Some(id) = current_object_id {
            // Only an object itself is callable: `__call__` is never inherited.
            if key == "__call__" && id != object_id {
                break;
            }
            if let Some(object) = self.objects.get(id) {
                if let Some(value) = object.props.get(key) {
                    crate::vm::profile::bump(if id == object_id { crate::vm::profile::Counter::Own } else { crate::vm::profile::Counter::ProtoWalk });
                    return value.clone();
                }
                if let Some(array) = self.standin_array(id)
                    && self.array_has_own_property(array, key)
                {
                    return self.get_array_prop(array, key);
                }
                current_object_id = object.prototype.id();
            } else {
                break;
            }
        }
        crate::vm::profile::bump(crate::vm::profile::Counter::Absent);
        Value::Undefined
    }

    pub fn set_prop(&mut self, object_id: usize, key: &str, value: Value) {
        self.touch_prop_key(key);
        if !self.typed_views.is_empty()
            && let Some(view) = self.typed_views.get(&object_id).copied()
            && let Some(numeric) = super::buffers::numeric_key(key)
        {
            if let super::buffers::NumericKey::Index(index) = numeric {
                self.typed_set_value(view, index, &value);
            }
            return;
        }
        let is_new = self.objects.get(object_id).is_some_and(|object| !object.props.contains_key(key));
        self.charge(if is_new { Self::PROP_BYTES + key.len() } else { 0 } + Self::value_bytes(&value));
        if let Some(object) = self.objects.get_mut(object_id) {
            object.props.insert(key, value);
        }
        if is_new {
            self.reshaped(object_id);
        }
    }

    /// The first own or inherited property `key` of an ordinary object, in one walk of its chain.
    pub(crate) fn find_slot(&self, object_id: usize, key: &str) -> Option<Slot> {
        if self.typed_views.contains_key(&object_id) {
            return self.object_has_property(object_id, key).then(|| match self.accessor_getter(object_id, key) {
                Some(getter) => Slot::Getter(getter),
                None => Slot::Data(self.get_prop(object_id, key)),
            });
        }
        let mut current = Some(object_id);
        let mut steps = 0usize;
        while let Some(id) = current {
            let object = self.objects.get(id)?;
            if let Some(value) = object.props.get(key) {
                return Some(Slot::Data(value.clone()));
            }
            if let Some((getter, _)) = self.js_accessors.get(&id).and_then(|keys| keys.get(key)) {
                return Some(Slot::Getter(getter.clone()));
            }
            if self.host_accessors.get(&id).is_some_and(|keys| keys.contains_key(key)) || self.standin_array(id).is_some_and(|array| self.array_has_own_property(array, key)) {
                return Some(Slot::Data(self.get_prop(object_id, key)));
            }
            steps += 1;
            if steps > self.objects.len() {
                return None;
            }
            current = object.prototype.id();
        }
        None
    }

    /// Whether `length` or an index is an accessor on the object or along its prototype chain.
    pub(crate) fn chain_has_index_accessor(&self, object_id: usize) -> bool {
        if self.js_accessors.is_empty() {
            return false;
        }
        let mut current = Some(object_id);
        let mut steps = 0usize;
        while let Some(id) = current {
            if self.js_accessors.get(&id).is_some_and(|keys| keys.keys().any(|key| key == "length" || key.as_bytes().first().is_some_and(u8::is_ascii_digit))) {
                return true;
            }
            steps += 1;
            if steps > self.objects.len() {
                return true;
            }
            current = self.objects.get(id).and_then(|object| object.prototype.id());
        }
        false
    }

    /// Whether the object has an own property whose key is an array index.
    pub(crate) fn object_has_index_key(&self, object_id: usize) -> bool {
        let digit = |key: &str| key.as_bytes().first().is_some_and(u8::is_ascii_digit);
        self.objects.get(object_id).is_some_and(|object| object.props.iter().any(|(key, _)| digit(key)))
            || self.js_accessors.get(&object_id).is_some_and(|keys| keys.keys().any(|key| digit(key)))
    }

    /// False when no accessor named `key` was ever defined on any object.
    #[inline]
    pub(crate) fn may_have_accessor_named(&self, key: &str) -> bool {
        let (word, bit) = accessor_name_bit(key);
        self.accessor_names[word] & bit != 0
    }

    /// The attributes of an own data property stored in the property map.
    #[inline]
    pub(crate) fn data_attrs(&self, object_id: usize, key: &str) -> Option<u8> {
        self.objects.get(object_id).and_then(|object| object.props.attrs(key))
    }

    /// Whether `key` is an own writable data property that no host accessor covers.
    pub(crate) fn has_plain_writable(&self, object_id: usize, key: &str) -> bool {
        self.objects.get(object_id).and_then(|object| object.props.attrs(key)).is_some_and(|attrs| attrs & super::property_map::attr::WRITABLE != 0)
            && self.host_accessor(object_id, key).is_none()
    }

    /// Replaces the value of an own property, if there is one. The caller records the write.
    #[inline]
    pub(crate) fn replace_own_value(&mut self, object_id: usize, key: &str, value: Value) -> bool {
        self.charge(Self::value_bytes(&value));
        let Some(slot) = self.objects.get_mut(object_id).and_then(|object| object.props.get_mut(key)) else { return false };
        *slot = value;
        true
    }

    pub fn delete_prop(&mut self, object_id: usize, key: &str) -> bool {
        if key.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            crate::runtime::builtins::arguments_map::note_delete(self, object_id, key);
        }
        self.touch_prop_key(key);
        self.reshaped(object_id);
        let accessor = self.delete_js_accessor(object_id, key) | self.take_host_accessor(object_id, key).is_some();
        if let Some(object) = self.objects.get_mut(object_id) {
            let index = object.props.index_of(key);
            let removed = object.props.remove(key).is_some();
            if let (Some(index), Some(accessors)) = (index, self.js_accessors.get_mut(&object_id)) {
                accessors.data_removed_at(index);
            }
            removed || accessor
        } else {
            accessor
        }
    }

    pub fn object_has_own_property(&self, object_id: usize, key: &str) -> bool {
        if let Some(view) = self.typed_views.get(&object_id)
            && let Some(numeric) = super::buffers::numeric_key(key)
        {
            return self.typed_element_index(*view, numeric).is_some();
        }
        self.objects
            .get(object_id)
            .map(|object| object.props.contains_key(key))
            .unwrap_or(false)
            || self.js_accessors.get(&object_id).is_some_and(|keys| keys.contains_key(key))
            || self.host_accessors.get(&object_id).is_some_and(|keys| keys.contains_key(key))
    }

    pub fn object_has_property(&self, object_id: usize, key: &str) -> bool {
        if let Some(view) = self.typed_views.get(&object_id)
            && let Some(numeric) = super::buffers::numeric_key(key)
        {
            return self.typed_element_index(*view, numeric).is_some();
        }
        let mut current_object_id = Some(object_id);
        while let Some(id) = current_object_id {
            if id != object_id
                && let Some(view) = self.typed_views.get(&id)
                && let Some(numeric) = super::buffers::numeric_key(key)
            {
                return self.typed_element_index(*view, numeric).is_some();
            }
            if let Some(object) = self.objects.get(id) {
                if object.props.contains_key(key)
                    || self.js_accessors.get(&id).is_some_and(|keys| keys.contains_key(key))
                    || self.host_accessors.get(&id).is_some_and(|keys| keys.contains_key(key))
                    || self.standin_array(id).is_some_and(|array| self.array_has_own_property(array, key))
                {
                    return true;
                }
                current_object_id = object.prototype.id();
            } else {
                break;
            }
        }
        false
    }

    /// The array indices below `limit` that `object_id` or its prototypes
    /// have, ascending: what a generic array method visits on an array-like.
    pub fn index_keys_below(&self, object_id: usize, limit: usize) -> Vec<usize> {
        if let Some(view) = self.typed_views.get(&object_id) {
            return (0..self.typed_length(*view).min(limit)).collect();
        }
        let mut indices = Vec::new();
        let mut current = Some(object_id);
        while let Some(id) = current {
            let Some(object) = self.objects.get(id) else { break };
            let accessors = self.js_accessors.get(&id).into_iter().flat_map(|keys| keys.keys()).map(String::as_str);
            for key in object.props.keys().chain(accessors) {
                if let Ok(index) = key.parse::<usize>()
                    && index < limit
                    && index.to_string() == *key
                {
                    indices.push(index);
                }
            }
            if let Some(array) = self.standin_array(id) {
                indices.extend((0..self.array_len(array).min(limit)).filter(|&index| !self.array_is_hole(array, index)));
            }
            current = object.prototype.id();
        }
        indices.sort_unstable();
        indices.dedup();
        indices
    }

    /// Whether an object on a prototype chain may add keys to a `for in` loop.
    pub(crate) fn may_enumerate(&self, id: usize) -> bool {
        use super::property_map::attr;
        self.objects.get(id).is_some_and(|object| object.props.iter_with_attrs().any(|(_, _, attrs)| attrs & attr::ENUMERABLE != 0))
            || self.js_accessors.contains_key(&id)
            || self.host_accessors.contains_key(&id)
            || self.standin_array(id).is_some()
    }

    /// Gives a new object its properties: nothing remembers a lookup on it yet.
    pub(crate) fn fill_object(&mut self, object: usize, props: super::property_map::PropertyMap) {
        if let Some(object) = self.objects.get_mut(object) {
            object.props = props;
        }
    }

    /// A new object that has `values`, which it takes, under `names`; `form` remembers its keys.
    ///
    /// # Safety
    /// There are as many values as names, and nothing else owns them after this.
    pub(crate) unsafe fn object_of<'a>(&mut self, names: impl ExactSizeIterator<Item = &'a crate::runtime::JsStr>, values: *const Value, form: Option<&mut Form>) -> usize {
        let count = names.len();
        let id = self.alloc_object();
        // SAFETY: the caller's.
        let texts = unsafe { std::slice::from_raw_parts(values, count) }.iter().map(Self::value_bytes).sum::<usize>();
        let props = match form {
            Some(Form { props: Some(props), bytes }) => {
                self.charge(*bytes);
                let mut own = Vec::with_capacity(count);
                // SAFETY: the same, and there is room.
                unsafe {
                    std::ptr::copy_nonoverlapping(values, own.as_mut_ptr(), count);
                    own.set_len(count);
                }
                props.with_values(own)
            }
            form => {
                let mut props = super::property_map::PropertyMap::with_room(count);
                let mut bytes = 0;
                for (index, name) in names.enumerate() {
                    // SAFETY: the same.
                    props.append(name, unsafe { values.add(index).read() });
                    bytes += Self::PROP_BYTES + name.len();
                }
                self.charge(bytes);
                if let Some(form) = form.filter(|_| props.is_shared()) {
                    *form = Form { props: Some(props.with_values(Vec::new())), bytes };
                }
                props
            }
        };
        self.charge(texts);
        self.fill_object(id, props);
        id
    }

    /// The properties of an object that are all it has: data, with no rules of its own.
    pub(crate) fn plain_members(&self, id: usize) -> Option<&super::property_map::PropertyMap> {
        let object = self.objects.get(id)?;
        let special = object.proxy
            || object.host_names
            || self.typed_views.contains_key(&id)
            || self.js_accessors.contains_key(&id)
            || self.host_accessors.contains_key(&id)
            || self.wrapped_primitives.contains_key(&id)
            || self.host_function_binding(id).is_some()
            || self.standin_array(id).is_some();
        (!special).then_some(&object.props)
    }

    /// Whether an object or array and its prototypes have no `toJSON`.
    pub(crate) fn lacks_to_json(&self, value: &Value) -> bool {
        match value {
            Value::Object(id) => self.lacks_on_chain(*id, "toJSON"),
            Value::Array(id) => {
                (self.array_props.is_empty() || !self.array_props.contains_key(id))
                    && !self.is_exotic(value)
                    && self.array_prototype_id.is_some_and(|home| self.lacks_on_chain(home, "toJSON"))
            }
            _ => false,
        }
    }

    /// Copies the enumerable properties of `source` but those `excluded` to `target`, which has
    /// none yet. `false`, with nothing done, when that could run script or needs more care.
    pub(crate) fn copy_plain(&mut self, target: usize, source: usize, excluded: &[Value]) -> bool {
        use super::property_map::attr;
        if self.typed_views.contains_key(&source) || self.js_accessors.contains_key(&source) || self.host_accessors.contains_key(&source) {
            return false;
        }
        let (Some(from), Some(into)) = (self.objects.get(source), self.objects.get(target)) else { return false };
        let names = excluded.iter().all(|key| matches!(key, Value::String(name) if !name.has_lone()));
        if from.proxy || !names || !into.props.is_empty() || !into.extensible || into.proxy || into.on_chain.get() || self.standin_array(source).is_some() {
            return false;
        }
        let mut copied = super::property_map::PropertyMap::new();
        let mut bytes = 0;
        let whole = excluded.is_empty() && from.props.is_shared() && from.props.iter_with_attrs().all(|(key, _, attrs)| attrs == attr::DEFAULT && !internal::is_internal_key(key));
        if whole {
            copied = from.props.clone();
            bytes = from.props.iter().map(|(key, value)| Self::PROP_BYTES + key.len() + Self::value_bytes(value)).sum();
        }
        for (key, value, attrs) in from.props.iter_with_attrs() {
            if whole {
                break;
            }
            if internal::is_internal_key(key) || attrs & attr::ENUMERABLE == 0 || excluded.iter().any(|name| matches!(name, Value::String(name) if **name == *key)) {
                continue;
            }
            bytes += Self::PROP_BYTES + key.len() + Self::value_bytes(value);
            copied.append(key, value.clone());
        }
        self.charge(bytes);
        if let Some(object) = self.objects.get_mut(target) {
            object.props = copied;
        }
        true
    }

    /// The own enumerable string keys (`Object.keys`, `for-in`, spread).
    pub fn object_keys(&self, object_id: usize) -> Vec<String> {
        let mut keys: Vec<String> = match self.typed_views.get(&object_id) {
            Some(view) => (0..self.typed_length(*view)).map(|i| i.to_string()).collect(),
            None => Vec::new(),
        };
        keys.extend(self.named_object_keys(object_id));
        keys
    }

    fn named_object_keys(&self, object_id: usize) -> Vec<String> {
        use super::property_map::attr;
        if self.js_accessors.get(&object_id).is_some_and(|keys| !keys.is_empty()) {
            return self
                .own_keys_of_properties(object_id)
                .into_iter()
                .filter(|key| !internal::is_internal_key(key) && self.own_property_attrs(object_id, key).is_some_and(|a| a & attr::ENUMERABLE != 0))
                .collect();
        }
        self.objects
            .get(object_id)
            .map(|object| {
                object
                    .props
                    .iter_with_attrs()
                    .filter(|(key, _, attrs)| !internal::is_internal_key(key) && attrs & attr::ENUMERABLE != 0)
                    .map(|(key, _, _)| key.to_string())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Every own string key, enumerable or not (`getOwnPropertyNames`).
    pub fn object_property_names(&self, object_id: usize) -> Vec<String> {
        self.own_keys(object_id).into_iter().filter(|key| !internal::is_internal_key(key)).collect()
    }
}

impl Heap {
    /// The host accessor defined directly on `object_id` for `key` (not inherited).
    pub fn own_host_accessor(&self, object_id: usize, key: &str) -> Option<HostAccessor> {
        self.host_accessors.get(&object_id).and_then(|keys| keys.get(key)).copied()
    }
}

fn accessor_name_bit(key: &str) -> (usize, u64) {
    let hash = key.bytes().fold(0xcbf29ce484222325u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3));
    let slot = (hash >> 24) as usize & 255;
    (slot >> 6, 1 << (slot & 63))
}

/// What `find_slot` found: a value, or the getter of an accessor.
pub(crate) enum Slot {
    Data(Value),
    Getter(Value),
}

/// Keys in the order of `[[OwnPropertyKeys]]`: array indices ascending, then the rest as they came.
fn index_keys_first(keys: &mut [String]) {
    let mut past_name = false;
    let misplaced = keys.iter().any(|key| {
        let is_index = super::property_map::array_index(key).is_some();
        let found = is_index && past_name;
        past_name |= !is_index;
        found
    });
    if misplaced {
        keys.sort_by_key(|key| super::property_map::array_index(key).map_or((1, 0), |index| (0, index)));
    }
}
