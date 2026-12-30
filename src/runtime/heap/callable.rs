use crate::runtime::JsStr;
use super::Heap;
use super::captures::Captures;
use crate::ir::bytecode::BytecodeChunk;
use crate::runtime::Value;

impl Heap {
    pub fn set_eval_scope_bindings(&mut self, bindings: Vec<(String, Value)>) {
        self.eval_scope_bindings = bindings;
    }

    pub fn clear_eval_scope_bindings(&mut self) {
        self.eval_scope_bindings.clear();
    }

    pub fn eval_scope_bindings(&self) -> Vec<(String, Value)> {
        self.eval_scope_bindings.clone()
    }

    /// A closure of shared code; `cells` hold its captured variables in the order of the code's `capture_slots`.
    pub fn alloc_closure(&mut self, chunk: std::rc::Rc<BytecodeChunk>, captures: Captures) -> usize {
        self.charge(Self::OBJECT_BYTES + Self::CAPTURE_BYTES * captures.len());
        self.place_function(chunk, captures)
    }

    fn place_function(&mut self, chunk: std::rc::Rc<BytecodeChunk>, captures: Captures) -> usize {
        let index = super::place(&mut self.dynamic_chunks, &mut self.free.functions, chunk);
        self.note_function(index);
        if index < self.dynamic_captures.len() {
            self.dynamic_captures[index] = captures;
        } else {
            super::push(&mut self.dynamic_captures, captures);
        }
        index
    }

    /// The code of a function about to run, made now if it waited for that.
    pub(crate) fn ready_function(&mut self, function: usize) -> Option<std::rc::Rc<BytecodeChunk>> {
        let chunk = self.dynamic_chunks.get_mut(function)?;
        if let Some(later) = &chunk.later {
            *chunk = later.code(chunk);
        }
        Some(std::rc::Rc::clone(chunk))
    }

    /// Makes the code of `callee` if it is a function that waits for that; whether it did.
    #[inline(always)]
    pub(crate) fn make_ready(&mut self, callee: &Value) -> bool {
        match *callee {
            Value::DynamicFunction(function) if self.dynamic_chunks.get(function).is_some_and(|chunk| chunk.later.is_some()) => {
                self.ready_function(function).is_some()
            }
            _ => false,
        }
    }

    /// A cell holding a variable that closures share.
    pub(crate) fn alloc_cell(&mut self, value: Value) -> usize {
        self.charge(Self::CAPTURE_CELL_BYTES);
        let cell = super::place(&mut self.capture_cells, &mut self.free.cells, value);
        // Closures know their cells by 32 bits.
        assert!(cell <= u32::MAX as usize, "too many captured variables");
        cell
    }

    /// The cell of the variable in a local slot; its value moves there on first use.
    pub(crate) fn share_local(&mut self, local: &mut Value) -> usize {
        if let Value::Cell(cell) = local {
            return *cell;
        }
        let cell = self.alloc_cell(std::mem::replace(local, Value::Undefined));
        *local = Value::Cell(cell);
        cell
    }

    /// The value of the variable in a local slot.
    #[inline(always)]
    pub(crate) fn local<'a>(&'a self, local: &'a Value) -> &'a Value {
        match local {
            Value::Cell(cell) => &self.capture_cells[*cell],
            value => value,
        }
    }

    #[inline(always)]
    pub(crate) fn assign_local(&mut self, local: &mut Value, value: Value) {
        match local {
            Value::Cell(cell) => self.capture_cells[*cell] = value,
            local => *local = value,
        }
    }

    /// What a closure captured: the local slot of each variable and the cell it shares.
    #[inline(always)]
    pub fn captures(&self, function: usize) -> impl Iterator<Item = (usize, usize)> {
        let cells = self.dynamic_captures.get(function).map(|cells| &**cells).unwrap_or_default();
        let slots = match cells.is_empty() {
            true => None,
            false => self.dynamic_chunks[function].capture_slots.get(),
        };
        slots.map(|slots| &**slots).unwrap_or_default().iter().zip(cells).map(|(&(_, slot), &cell)| (slot as usize, cell as usize))
    }

    /// The object holding a function's own properties, if it has any yet.
    pub fn function_object(&self, dynamic: bool, index: usize) -> Option<usize> {
        self.function_objects.get(&(dynamic, index)).copied()
    }

    /// The object holding a function's own properties, made now if needed;
    /// it inherits from `Function.prototype`.
    pub fn function_object_mut(&mut self, dynamic: bool, index: usize) -> usize {
        if let Some(id) = self.function_objects.get(&(dynamic, index)) {
            return *id;
        }
        let id = self.alloc_object();
        let proto = self.special_function_prototype(dynamic, index).or_else(|| self.plain_function_prototype(dynamic, index));
        if proto.is_some() {
            self.set_prototype(id, proto);
        }
        if let Some(name) = self.declared_name(dynamic, index)
            && let Some(object) = self.objects.get_mut(id)
        {
            object.props.insert_with_attrs("name", name, super::property_map::attr::CONFIGURABLE);
        }
        self.function_objects.insert((dynamic, index), id);
        self.function_holders.insert(id, (dynamic, index));
        id
    }

    /// The prototype of a generator or async function.
    fn special_function_prototype(&self, dynamic: bool, index: usize) -> Option<usize> {
        let chunk = self.dynamic_chunks.get(index).filter(|_| dynamic)?;
        self.realm_data(self.function_realm(&Value::DynamicFunction(index))).special_functions[chunk.special_kind()?]
    }

    /// What a function inherits when nothing else was asked for.
    pub(crate) fn maker_prototype(&self, function: &Value) -> Option<usize> {
        match function {
            Value::DynamicFunction(index) => self.special_function_prototype(true, *index).or_else(|| self.plain_function_prototype(true, *index)),
            _ => self.prototype_of(self.function_realm(function), "Function"),
        }
    }

    fn plain_function_prototype(&self, dynamic: bool, index: usize) -> Option<usize> {
        let realm = if dynamic { self.function_realm(&Value::DynamicFunction(index)) } else { 0 };
        self.prototype_of(realm, "Function")
    }

    /// Runs `work` in the realm of a function, when that is another one.
    fn in_realm_of<T>(&mut self, function: &Value, work: impl FnOnce(&mut Self) -> T) -> Option<T> {
        let realm = self.function_realm(function);
        if realm == self.realm.number {
            return None;
        }
        let from = self.enter_realm(realm);
        let done = work(self);
        self.enter_realm(from);
        Some(done)
    }

    /// What a closure inherits from, when that is known to differ from other functions.
    pub(crate) fn function_parent(&self, index: usize) -> Option<usize> {
        match self.function_object(true, index) {
            Some(id) => self.get_proto(id),
            None => self.special_function_prototype(true, index),
        }
    }

    /// The object a function has as its `prototype` by now.
    pub(crate) fn own_function_prototype(&self, dynamic: bool, index: usize) -> Option<usize> {
        self.function_object(dynamic, index)?;
        self.own_data(dynamic, index, "prototype").as_object_id()
    }

    /// What a generator inherits from.
    pub(crate) fn generator_prototype(&self, generator: usize) -> Option<usize> {
        let state = self.generator_states.get(generator)?;
        let own = state.prototype.or_else(|| self.own_function_prototype(state.is_dynamic, state.dyn_index));
        let realm = if state.is_dynamic { self.function_realm(&Value::DynamicFunction(state.dyn_index)) } else { 0 };
        own.or(self.realm_data(realm).generator_prototypes[usize::from(state.async_requests.is_some())])
    }

    /// Makes the `prototype` of a generator's function if nothing asked for it so far, before
    /// `generator` is compared by it.
    pub(crate) fn settle_generator_prototype(&mut self, generator: &Value) {
        let Value::Generator(id) = *generator else { return };
        let Some(state) = self.generator_states.get(id).filter(|state| state.prototype.is_none() && state.is_dynamic) else { return };
        let function = state.dyn_index;
        if matches!(self.get_dynamic_function_prop(function, "prototype"), Value::Undefined) {
            self.ensure_dynamic_function_prototype(function);
        }
        let own = self.get_dynamic_function_prop(function, "prototype");
        let prototype = self.chain_object(&own);
        if let Some(state) = self.generator_states.get_mut(id) {
            state.prototype = prototype;
        }
    }

    /// The function whose property holder is `holder_id`, if any: a function's
    /// `[[Prototype]]` is stored as its holder, but scripts see the function.
    pub fn function_for_holder(&self, holder_id: usize) -> Option<Value> {
        self.function_holders.get(&holder_id).map(|&(dynamic, index)| {
            if dynamic { Value::DynamicFunction(index) } else { Value::Function(index) }
        })
    }

    /// Where a value's properties live, for accessor lookups: an object's
    /// own id, or a function's property object (else `Function.prototype`).
    pub fn property_holder(&self, value: &Value) -> Option<usize> {
        match value {
            Value::Object(id) => Some(*id),
            Value::Array(id) => self.array_accessor_holder(*id),
            Value::Function(index) | Value::DynamicFunction(index) => {
                let dynamic = matches!(value, Value::DynamicFunction(_));
                self.function_object(dynamic, *index).or_else(|| self.plain_function_prototype(dynamic, *index))
            }
            Value::BoundFunction(bound) => Some(bound.object),
            Value::Map(_) | Value::Set(_) | Value::Date(_) | Value::Promise(_) | Value::Generator(_) => {
                self.exotic_object(value).or_else(|| self.exotic_prototype(value)).or_else(|| self.built_in_prototype(value))
            }
            _ => None,
        }
    }

    fn own_data(&self, dynamic: bool, index: usize, key: &str) -> Value {
        match self.function_object(dynamic, index) {
            Some(id) => self.objects.get(id).and_then(|object| object.props.get(key).cloned()),
            None if key == "name" => self.declared_name(dynamic, index),
            None => None,
        }
        .unwrap_or(Value::Undefined)
    }

    fn set_own(&mut self, dynamic: bool, index: usize, key: &str, value: Value) {
        self.touch_prop_key(key);
        let id = self.function_object_mut(dynamic, index);
        if self.js_accessors.get(&id).is_some_and(|keys| keys.contains_key(key)) {
            return;
        }
        // The function had its `prototype` all along, it is only made when asked for.
        let implied = key == "prototype"
            && (!dynamic || self.dynamic_chunks.get(index).is_some_and(|chunk| chunk.has_prototype()));
        if let Some(object) = self.objects.get_mut(id) {
            if implied && !object.props.contains_key(key) {
                object.props.insert_with_attrs(key, value, super::property_map::attr::WRITABLE);
            } else if key == "name" {
                // `name` is read-only and not enumerable (but configurable).
                object.props.insert_with_attrs(key, value, super::property_map::attr::CONFIGURABLE);
            } else {
                object.props.insert(key, value);
            }
        }
        self.reshaped(id);
    }

    pub fn get_function_prop(&self, func_index: usize, key: &str) -> Value {
        self.own_data(false, func_index, key)
    }

    pub fn set_function_prop(&mut self, func_index: usize, key: &str, value: Value) {
        self.touch_prop_key(key);
        self.set_own(false, func_index, key, value);
    }

    pub fn ensure_function_prototype(&mut self, func_index: usize) -> usize {
        if let Some(made) = self.in_realm_of(&Value::Function(func_index), |heap| heap.ensure_function_prototype(func_index)) {
            return made;
        }
        let own = self.get_function_prop(func_index, "prototype");
        if let Some(prototype_id) = self.chain_object(&own) {
            return prototype_id;
        }
        if let Some(fallback) = self.realm.object_prototype_id.filter(|_| self.function_object(false, func_index).is_some_and(|holder| self.object_has_own_property(holder, "prototype"))) {
            return fallback;
        }
        let prototype_id = self.alloc_object();
        self.link_prototype(false, func_index, prototype_id, Value::Function(func_index));
        prototype_id
    }

    pub fn get_dynamic_function_prop(&self, dynamic_function_index: usize, key: &str) -> Value {
        self.own_data(true, dynamic_function_index, key)
    }

    pub fn set_dynamic_function_prop(&mut self, dynamic_function_index: usize, key: &str, value: Value) {
        self.touch_prop_key(key);
        self.set_own(true, dynamic_function_index, key, value);
    }

    pub fn ensure_dynamic_function_prototype(&mut self, dynamic_function_index: usize) -> usize {
        if let Some(made) = self.in_realm_of(&Value::DynamicFunction(dynamic_function_index), |heap| heap.ensure_dynamic_function_prototype(dynamic_function_index)) {
            return made;
        }
        let own = self.get_dynamic_function_prop(dynamic_function_index, "prototype");
        if let Some(prototype_id) = self.chain_object(&own) {
            return prototype_id;
        }
        if let Some(fallback) = self.realm.object_prototype_id.filter(|_| self.dynamic_function_has_own_property(dynamic_function_index, "prototype")) {
            return fallback;
        }
        let kind = self.dynamic_chunks.get(dynamic_function_index).filter(|chunk| chunk.is_generator).and_then(|chunk| chunk.special_kind());
        if let Some(kind) = kind {
            // No constructor: only its generators inherit from it.
            let prototype_id = self.alloc_object_with_prototype(self.realm.generator_prototypes[kind]);
            let holder = self.function_object_mut(true, dynamic_function_index);
            self.define_own_data(holder, "prototype", Value::Object(prototype_id), super::property_map::attr::WRITABLE);
            return prototype_id;
        }
        let prototype_id = self.alloc_object();
        self.link_prototype(true, dynamic_function_index, prototype_id, Value::DynamicFunction(dynamic_function_index));
        prototype_id
    }

    /// Makes the `prototype` a closure has from its start, before its own keys are looked at.
    pub(crate) fn settle_prototype(&mut self, value: &Value) {
        if let Value::DynamicFunction(index) = *value
            && self.dynamic_chunks.get(index).is_some_and(|chunk| chunk.has_prototype())
            && !self.dynamic_function_has_own_property(index, "prototype")
        {
            self.ensure_dynamic_function_prototype(index);
        }
    }

    /// Points a function's new prototype object and the function at each other.
    fn link_prototype(&mut self, dynamic: bool, index: usize, prototype_id: usize, constructor: Value) {
        use super::property_map::attr;
        self.charge(2 * Self::PROP_BYTES);
        self.define_own_data(prototype_id, "constructor", constructor, attr::HIDDEN);
        let holder = self.function_object_mut(dynamic, index);
        self.define_own_data(holder, "prototype", Value::Object(prototype_id), attr::WRITABLE);
    }

    /// The object holding a function value's own properties, made now if
    /// needed; its prototype is the function's `[[Prototype]]`.
    pub fn function_holder(&mut self, value: &Value) -> Option<usize> {
        match value {
            Value::Function(index) => Some(self.function_object_mut(false, *index)),
            Value::DynamicFunction(index) => Some(self.function_object_mut(true, *index)),
            _ => None,
        }
    }

    /// A property a function inherits from its `[[Prototype]]` chain (a
    /// derived class's parent, then `Function.prototype`).
    pub fn inherited_function_prop(&self, dynamic: bool, index: usize, key: &str) -> Value {
        let mut current = if dynamic { self.function_parent(index) } else { self.function_object(false, index).and_then(|id| self.get_proto(id)) };
        let mut steps = 0usize;
        while let Some(id) = current {
            if let Some(value) = self.objects.get(id).and_then(|object| object.props.get(key)) {
                return value.clone();
            }
            steps += 1;
            if steps > self.objects.len() {
                break;
            }
            current = self.get_proto(id);
        }
        Value::Undefined
    }

    pub fn function_has_own_property(&self, function_index: usize, key: &str) -> bool {
        self.function_object(false, function_index).is_some_and(|id| self.object_has_own_property(id, key))
    }

    pub fn dynamic_function_has_own_property(&self, index: usize, key: &str) -> bool {
        match self.function_object(true, index) {
            Some(id) => self.object_has_own_property(id, key),
            None => key == "name" && self.declared_name(true, index).is_some(),
        }
    }

    pub fn function_keys(&self, function_index: usize) -> Vec<String> {
        let keys = self.function_object(false, function_index).map(|id| self.object_property_names(id)).unwrap_or_default();
        self.with_length(false, function_index, keys)
    }

    pub fn dynamic_function_keys(&self, index: usize) -> Vec<String> {
        let keys = match self.function_object(true, index) {
            Some(id) => self.object_property_names(id),
            None => self.declared_name(true, index).map(|_| "name".to_string()).into_iter().collect(),
        };
        self.with_length(true, index, keys)
    }

    /// `length` is computed until it is redefined, so the stored keys lack it.
    fn with_length(&self, dynamic: bool, index: usize, mut keys: Vec<String>) -> Vec<String> {
        if !self.function_prop_deleted(dynamic, index, "length") && !keys.iter().any(|key| key == "length") {
            keys.insert(0, "length".to_string());
        }
        keys.retain(|key| self.symbol_id_for_property_key(key).is_none());
        let is_index = |key: &String| key.parse::<u32>().is_ok_and(|n| n.to_string() == *key && n != u32::MAX);
        let (mut ordered, rest): (Vec<String>, Vec<String>) = keys.into_iter().partition(is_index);
        let mut rest = rest;
        for standard in ["length", "name", "prototype"] {
            if let Some(position) = rest.iter().position(|key| key == standard) {
                ordered.push(rest.remove(position));
            }
        }
        ordered.extend(rest);
        ordered
    }

    /// A deleted `name` or `length` leaves a marker in the function's property object: reads then
    /// go on to `Function.prototype`.
    fn deleted_marker(key: &str) -> Option<&'static str> {
        match key {
            "name" => Some("__liora_deleted_name"),
            "length" => Some("__liora_deleted_length"),
            _ => None,
        }
    }

    pub fn function_prop_deleted(&self, dynamic: bool, index: usize, key: &str) -> bool {
        let Some(marker) = Self::deleted_marker(key) else { return false };
        self.function_object(dynamic, index).is_some_and(|id| self.objects.get(id).is_some_and(|object| object.props.contains_key(marker)))
    }

    fn delete_function_own(&mut self, dynamic: bool, index: usize, key: &str) -> bool {
        self.touch_prop_key(key);

        let marker = Self::deleted_marker(key);
        if marker.is_some() {
            self.function_object_mut(dynamic, index);
        }
        let Some(id) = self.function_object(dynamic, index) else { return true };
        if !self.deletion_allowed(id, key) {
            return false;
        }
        self.delete_prop(id, key);
        if let Some(marker) = marker {
            self.set_prop(id, marker, Value::Bool(true));
        }
        true
    }

    pub fn delete_function_prop(&mut self, function_index: usize, key: &str) -> bool {
        self.delete_function_own(false, function_index, key)
    }

    pub fn delete_dynamic_function_prop(&mut self, index: usize, key: &str) -> bool {
        self.delete_function_own(true, index, key)
    }
}

impl Heap {
    /// A new function value that runs the shared chunk `chunk`, with no captures.
    pub fn alloc_shared_dynamic_function(&mut self, chunk: std::rc::Rc<BytecodeChunk>) -> usize {
        self.charge(Self::OBJECT_BYTES);
        self.place_function(chunk, Captures::default())
    }
}

impl Heap {
    /// The own properties of a function that are only implied until it is closed: its `length`
    /// and `name` (and `prototype`, which the caller reads first) get stored with their attributes.
    pub fn store_implied_function_props(&mut self, value: &crate::runtime::Value) {
        use crate::runtime::Value;
        let (dynamic, index) = match value {
            Value::Function(index) => (false, *index),
            Value::DynamicFunction(index) => (true, *index),
            _ => return,
        };
        let holder = self.function_object_mut(dynamic, index);
        for key in ["length", "name"] {
            if self.function_prop_deleted(dynamic, index, key) || self.objects.get(holder).is_some_and(|object| object.props.contains_key(key)) || self.js_accessors.get(&holder).is_some_and(|keys| keys.contains_key(key)) {
                continue;
            }
            let found = crate::vm::props::resolve_get_prop(value, key, None, self);
            self.define_own_data(holder, key, found, super::property_map::attr::CONFIGURABLE);
        }
    }

    /// Whether a write to `key` on a function may change it. `name` and `length`
    /// are read-only unless defined writable; any other key is writable.
    pub fn function_prop_writable(&self, dynamic: bool, index: usize, key: &str) -> bool {
        let implicit = key == "name" || key == "length";
        let Some(holder) = self.function_object(dynamic, index) else {
            // Nothing stored yet: the implicit `name`/`length` are read-only.
            return !implicit;
        };
        if !implicit && self.own_property_attrs(holder, key).is_none() {
            return self.is_extensible(holder);
        }
        if !implicit && self.own_js_accessor(holder, key).is_some() {
            return true;
        }
        self.own_property_attrs(holder, key)
            .is_some_and(|attrs| attrs & super::property_map::attr::WRITABLE != 0)
    }
}

/// A write to a function's read-only `name` or `length`.
pub fn refuses_function_write(heap: &Heap, value: &crate::runtime::Value, key: &str) -> bool {
    use crate::runtime::Value;
    match value {
        Value::Function(index) => !heap.function_prop_writable(false, *index, key),
        Value::DynamicFunction(index) => !heap.function_prop_writable(true, *index, key),
        _ => false,
    }
}

impl Heap {
    /// The name a closure's source declares. It becomes an own `name` when the
    /// closure gets an object for its properties; until then reads compute it.
    fn declared_name(&self, dynamic: bool, index: usize) -> Option<Value> {
        if !dynamic {
            return None;
        }
        Some(Value::String(JsStr::from(self.dynamic_chunks.get(index)?.declared_name().unwrap_or_default())))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn assigning_prototype_keeps_it_hidden_and_permanent() {
        let script = "function F() {}\nF.prototype = { a: 1 };\nvar keys = [];\nfor (var key in F) keys.push(key);\nprint(keys.length, delete F.prototype, JSON.stringify(Object.getOwnPropertyDescriptor(F, 'prototype')).includes('\"configurable\":false'));";
        assert_eq!(crate::realm::printed_by(script), ["0 false true"]);
    }

    #[test]
    fn a_deleted_name_or_length_is_gone_from_the_function() {
        let script = "function f(a, b) {}\nprint(delete f.length, f.hasOwnProperty('length'), f.length, Object.getOwnPropertyDescriptor(f, 'length'));\nprint(delete f.name, f.hasOwnProperty('name'), f.name === '');\nObject.defineProperty(f, 'name', { value: 'g', configurable: true });\nprint(f.hasOwnProperty('name'), f.name);";
        assert_eq!(crate::realm::printed_by(script), ["true false 0 undefined", "true false true", "true g"]);
    }
}
