use super::{Heap, HostAccessor};
use crate::runtime::Value;

impl Heap {
    /// Allocate a synchronous, non-constructible host function. The binding is
    /// private heap metadata: scripts cannot forge it by copying properties.
    pub fn alloc_host_function(&mut self, binding: u32, name: &str, length: u16) -> Value {
        let id = self.alloc_object();
        self.host_functions.insert(id, binding);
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
                return Some(*accessor);
            }
            let object = self.objects.get(id)?;
            if object.props.contains_key(key) {
                return None;
            }
            current = object.prototype;
        }
        None
    }

    /// Makes `key` on `object_id` an accessor property. A `None` half keeps
    /// what was defined before, so a getter and a setter can come separately.
    pub fn define_js_accessor(&mut self, object_id: usize, key: &str, get: Option<Value>, set: Option<Value>) {
        if let Some(object) = self.objects.get_mut(object_id) {
            object.props.remove(key);
        }
        let entry = self
            .js_accessors
            .entry(object_id)
            .or_default()
            .entry(key.to_string())
            .or_insert((Value::Undefined, Value::Undefined));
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
            if let Some(found) = self.js_accessors.get(&id).and_then(|keys| keys.get(key)) {
                return Some(found.clone());
            }
            let object = self.objects.get(id)?;
            if object.props.contains_key(key) {
                return None;
            }
            current = object.prototype;
        }
        None
    }

    /// The accessor defined on `object_id` itself.
    pub fn own_js_accessor(&self, object_id: usize, key: &str) -> Option<(Value, Value)> {
        self.js_accessors.get(&object_id).and_then(|keys| keys.get(key)).cloned()
    }

    /// Removes an own accessor; true if there was one.
    pub fn delete_js_accessor(&mut self, object_id: usize, key: &str) -> bool {
        self.js_accessors.get_mut(&object_id).is_some_and(|keys| keys.remove(key).is_some())
    }

    /// Parks the continuation of a builtin that returns an invocation; the
    /// VM takes it when it performs that call.
    pub(crate) fn park_native_then(&mut self, then: crate::runtime::builtins::native_call::NativeThen) {
        self.native_then = Some(crate::runtime::builtins::native_call::Parked(then));
    }

    pub(crate) fn take_native_then(&mut self) -> Option<crate::runtime::builtins::native_call::NativeThen> {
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
            && let Some(index) = super::buffers::index_key(key)
        {
            return self.typed_get(*view, index);
        }
        if key == "__call__" && self.host_function_binding(object_id).is_some() {
            return Value::Builtin(super::b("Host", "call"));
        }
        let mut current_object_id = Some(object_id);
        while let Some(id) = current_object_id {
            if let Some(object) = self.objects.get(id) {
                if let Some(value) = object.props.get(key) {
                    return value.clone();
                }
                current_object_id = object.prototype;
            } else {
                break;
            }
        }
        Value::Undefined
    }

    pub fn set_prop(&mut self, object_id: usize, key: &str, value: Value) {
        if !self.typed_views.is_empty()
            && let Some(view) = self.typed_views.get(&object_id).copied()
            && let Some(index) = super::buffers::index_key(key)
        {
            self.typed_set_number(view, index, crate::runtime::builtins::to_number(&value));
            return;
        }
        if let Some(object) = self.objects.get_mut(object_id) {
            object.props.insert(key.to_string(), value);
        }
    }

    pub fn delete_prop(&mut self, object_id: usize, key: &str) -> bool {
        let accessor = self.delete_js_accessor(object_id, key);
        if let Some(object) = self.objects.get_mut(object_id) {
            object.props.remove(key).is_some() || accessor
        } else {
            accessor
        }
    }

    pub fn object_has_own_property(&self, object_id: usize, key: &str) -> bool {
        if let Some(view) = self.typed_views.get(&object_id)
            && let Some(index) = super::buffers::index_key(key)
        {
            return index < view.length;
        }
        self.objects
            .get(object_id)
            .map(|object| object.props.contains_key(key))
            .unwrap_or(false)
            || self.js_accessors.get(&object_id).is_some_and(|keys| keys.contains_key(key))
    }

    pub fn object_has_property(&self, object_id: usize, key: &str) -> bool {
        let mut current_object_id = Some(object_id);
        while let Some(id) = current_object_id {
            if let Some(object) = self.objects.get(id) {
                if object.props.contains_key(key)
                    || self.js_accessors.get(&id).is_some_and(|keys| keys.contains_key(key))
                {
                    return true;
                }
                current_object_id = object.prototype;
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
            return (0..view.length.min(limit)).collect();
        }
        let mut indices = Vec::new();
        let mut current = Some(object_id);
        while let Some(id) = current {
            let Some(object) = self.objects.get(id) else { break };
            let accessors = self.js_accessors.get(&id).into_iter().flat_map(|keys| keys.keys());
            for key in object.props.keys().chain(accessors) {
                if let Ok(index) = key.parse::<usize>()
                    && index < limit
                    && index.to_string() == *key
                {
                    indices.push(index);
                }
            }
            current = object.prototype;
        }
        indices.sort_unstable();
        indices.dedup();
        indices
    }

    pub fn object_keys(&self, object_id: usize) -> Vec<String> {
        if let Some(view) = self.typed_views.get(&object_id) {
            return (0..view.length).map(|i| i.to_string()).collect();
        }
        self.objects
            .get(object_id)
            .map(|object| {
                object
                    .props
                    .iter()
                    .filter_map(|(key, value)| {
                        if key.starts_with("__") || matches!(value, Value::Builtin(_)) {
                            None
                        } else {
                            Some(key.clone())
                        }
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn object_property_names(&self, object_id: usize) -> Vec<String> {
        self.objects
            .get(object_id)
            .map(|object| {
                object
                    .props
                    .keys()
                    .filter(|key| !key.starts_with("__"))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }
}
