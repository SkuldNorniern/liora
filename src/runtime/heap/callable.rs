use crate::runtime::JsStr;
use super::Heap;
use crate::ir::bytecode::BytecodeChunk;
use crate::runtime::{DynamicCapture, Value};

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

    pub fn set_eval_outer_chunks(&mut self, chunks: &std::rc::Rc<crate::vm::ChunkTable>) {
        self.eval_outer_chunks = std::rc::Rc::clone(chunks);
    }

    pub fn clear_eval_outer_chunks(&mut self) {
        self.eval_outer_chunks = Default::default();
    }

    pub fn eval_outer_chunk(&self, function_index: usize) -> Option<&BytecodeChunk> {
        self.eval_outer_chunks.get(function_index)
    }

    pub fn alloc_dynamic_function_with_captures(
        &mut self,
        chunk: BytecodeChunk,
        captures: Vec<DynamicCapture>,
    ) -> usize {
        let dynamic_function_index = self.dynamic_chunks.len();
        self.dynamic_chunks.push(std::rc::Rc::new(chunk));
        if dynamic_function_index < self.dynamic_captures.len() {
            self.dynamic_captures[dynamic_function_index] = captures;
        } else {
            self.dynamic_captures.push(captures);
        }
        dynamic_function_index
    }

    /// The cell for local `slot` of live frame `frame_id`, made on first use
    /// with `value`.
    /// A function with captures whose code is already shared (no per-closure copy of the chunk).
    pub fn alloc_shared_dynamic_function_with_captures(&mut self, chunk: std::rc::Rc<BytecodeChunk>, captures: Vec<DynamicCapture>) -> usize {
        self.charge(Self::OBJECT_BYTES + Self::CAPTURE_BYTES * captures.len());
        let dynamic_function_index = self.dynamic_chunks.len();
        self.dynamic_chunks.push(chunk);
        if dynamic_function_index < self.dynamic_captures.len() {
            self.dynamic_captures[dynamic_function_index] = captures;
        } else {
            self.dynamic_captures.push(captures);
        }
        dynamic_function_index
    }

    pub(crate) fn capture_cell_for(&mut self, frame_id: usize, frame_index: usize, slot: u32, value: Value) -> usize {
        self.charge(Self::CAPTURE_CELL_BYTES);
        let cells = self.cells_by_frame.entry(frame_id).or_default();
        if let Some((_, cell)) = cells.iter().find(|(s, _)| *s == slot) {
            return *cell;
        }
        let cell = self.capture_cells.len();
        self.capture_cells.push(value);
        self.cell_owner.push(Some((frame_id, frame_index, slot)));
        cells.push((slot, cell));
        cell
    }

    /// The frame is exiting: its cells keep the slots' last values.
    #[inline]
    pub(crate) fn flush_frame_cells(&mut self, frame_id: usize, read: impl Fn(u32) -> Option<Value>) {
        if self.cells_by_frame.is_empty() {
            return;
        }
        let Some(cells) = self.cells_by_frame.remove(&frame_id) else {
            return;
        };
        for (slot, cell) in cells {
            if let Some(value) = read(slot) {
                self.capture_cells[cell] = value;
            }
            self.cell_owner[cell] = None;
        }
    }

    /// The variable in `slot` gets a new binding: the closures that share
    /// its cell keep `value` (the old binding's last value) there.
    pub(crate) fn renew_frame_cell(&mut self, frame_id: usize, slot: u32, value: Value) {
        let Some(cells) = self.cells_by_frame.get_mut(&frame_id) else { return };
        let Some(at) = cells.iter().position(|(s, _)| *s == slot) else { return };
        let (_, cell) = cells.remove(at);
        self.capture_cells[cell] = value;
        self.cell_owner[cell] = None;
    }

    /// The frame is suspending (a `yield` or an `await`): its cells keep
    /// the slots' values and are handed back for the frame that resumes.
    pub(crate) fn suspend_frame_cells(&mut self, frame_id: usize, read: impl Fn(u32) -> Option<Value>) -> Vec<(u32, usize)> {
        let cells = self.cells_by_frame.remove(&frame_id).unwrap_or_default();
        for &(slot, cell) in &cells {
            if let Some(value) = read(slot) {
                self.capture_cells[cell] = value;
            }
            self.cell_owner[cell] = None;
        }
        cells
    }

    /// A resumed frame owns its cells again; returns each slot's current
    /// value, which closures may have changed while it was suspended.
    pub(crate) fn resume_frame_cells(&mut self, cells: &[(u32, usize)], frame_id: usize, frame_index: usize) -> Vec<(u32, Value)> {
        let mut values = Vec::with_capacity(cells.len());
        for &(slot, cell) in cells {
            self.cell_owner[cell] = Some((frame_id, frame_index, slot));
            values.push((slot, self.capture_cells[cell].clone()));
        }
        if !cells.is_empty() {
            self.cells_by_frame.entry(frame_id).or_default().extend_from_slice(cells);
        }
        values
    }

    /// A capture's value when no frame is at hand: its cell, else its copy.
    pub(crate) fn capture_snapshot(&self, capture: &DynamicCapture) -> Value {
        capture
            .cell
            .and_then(|cell| self.capture_cells.get(cell).cloned())
            .unwrap_or_else(|| capture.value.clone())
    }

    pub fn dynamic_captures_slice(&self, dynamic_function_index: usize) -> &[DynamicCapture] {
        self.dynamic_captures
            .get(dynamic_function_index)
            .map(Vec::as_slice)
            .unwrap_or(&[])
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
        let proto = match self.intrinsic("Function") {
            Value::Object(function) => match self.get_prop(function, "prototype") {
                Value::Object(proto) => Some(proto),
                _ => None,
            },
            _ => None,
        };
        if proto.is_some() {
            self.set_prototype(id, proto);
        }
        if let Some(name) = self.declared_name(dynamic, index)
            && let Some(object) = self.objects.get_mut(id)
        {
            object.props.insert_with_attrs("name".to_string(), name, super::property_map::attr::CONFIGURABLE);
        }
        self.function_objects.insert((dynamic, index), id);
        id
    }

    /// The function whose property holder is `holder_id`, if any: a function's
    /// `[[Prototype]]` is stored as its holder, but scripts see the function.
    pub fn function_for_holder(&self, holder_id: usize) -> Option<Value> {
        self.function_objects.iter().find(|(_, id)| **id == holder_id).map(|(&(dynamic, index), _)| {
            if dynamic { Value::DynamicFunction(index) } else { Value::Function(index) }
        })
    }

    /// Where a value's properties live, for accessor lookups: an object's
    /// own id, or a function's property object (else `Function.prototype`).
    pub fn property_holder(&self, value: &Value) -> Option<usize> {
        match value {
            Value::Object(id) => Some(*id),
            Value::Function(index) | Value::DynamicFunction(index) => {
                let dynamic = matches!(value, Value::DynamicFunction(_));
                self.function_object(dynamic, *index).or_else(|| match self.intrinsic("Function") {
                    Value::Object(function) => match self.get_prop(function, "prototype") {
                        Value::Object(proto) => Some(proto),
                        _ => None,
                    },
                    _ => None,
                })
            }
            Value::BoundFunction(bound) => Some(bound.object),
            Value::Map(_) | Value::Set(_) | Value::Date(_) | Value::Promise(_) | Value::Generator(_) => {
                self.exotic_object(value).or_else(|| self.exotic_prototype(value))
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
        if let Some(object) = self.objects.get_mut(id) {
            if key == "name" {
                // `name` is read-only and not enumerable (but configurable).
                object.props.insert_with_attrs(key.to_string(), value, super::property_map::attr::CONFIGURABLE);
            } else {
                object.props.insert(key.to_string(), value);
            }
        }
    }

    pub fn get_function_prop(&self, func_index: usize, key: &str) -> Value {
        self.own_data(false, func_index, key)
    }

    pub fn set_function_prop(&mut self, func_index: usize, key: &str, value: Value) {
        self.touch_prop_key(key);
        self.set_own(false, func_index, key, value);
    }

    pub fn ensure_function_prototype(&mut self, func_index: usize) -> usize {
        let own = self.get_function_prop(func_index, "prototype");
        if let Some(prototype_id) = self.chain_object(&own) {
            return prototype_id;
        }
        let prototype_id = self.alloc_object();
        self.set_prop(prototype_id, "constructor", Value::Function(func_index));
        self.hide_constructor(prototype_id);
        self.set_function_prop(func_index, "prototype", Value::Object(prototype_id));
        let holder = self.function_object_mut(false, func_index);
        self.set_own_property_attrs(holder, "prototype", super::property_map::attr::WRITABLE);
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
        let own = self.get_dynamic_function_prop(dynamic_function_index, "prototype");
        if let Some(prototype_id) = self.chain_object(&own) {
            return prototype_id;
        }
        let prototype_id = self.alloc_object();
        self.set_prop(prototype_id, "constructor", Value::DynamicFunction(dynamic_function_index));
        self.hide_constructor(prototype_id);
        self.set_dynamic_function_prop(dynamic_function_index, "prototype", Value::Object(prototype_id));
        let holder = self.function_object_mut(true, dynamic_function_index);
        self.set_own_property_attrs(holder, "prototype", super::property_map::attr::WRITABLE);
        prototype_id
    }

    fn hide_constructor(&mut self, prototype_id: usize) {
        self.set_own_property_attrs(prototype_id, "constructor", super::property_map::attr::HIDDEN);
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
        let mut current = self.function_object(dynamic, index).and_then(|id| self.get_proto(id));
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
        self.function_object(false, function_index).map(|id| self.object_property_names(id)).unwrap_or_default()
    }

    pub fn dynamic_function_keys(&self, index: usize) -> Vec<String> {
        match self.function_object(true, index) {
            Some(id) => self.object_property_names(id),
            None => self.declared_name(true, index).map(|_| "name".to_string()).into_iter().collect(),
        }
    }

    pub fn delete_function_prop(&mut self, function_index: usize, key: &str) {
        self.touch_prop_key(key);
        if let Some(id) = self.function_object(false, function_index) {
            self.delete_prop(id, key);
        }
    }

    pub fn delete_dynamic_function_prop(&mut self, index: usize, key: &str) {
        self.touch_prop_key(key);
        if key == "name" {
            self.function_object_mut(true, index);
        }
        if let Some(id) = self.function_object(true, index) {
            self.delete_prop(id, key);
        }
    }
}

impl Heap {
    /// A new function value that runs the shared chunk `chunk`, with no captures.
    pub fn alloc_shared_dynamic_function(&mut self, chunk: std::rc::Rc<BytecodeChunk>) -> usize {
        self.charge(Self::OBJECT_BYTES);
        let index = self.dynamic_chunks.len();
        self.dynamic_chunks.push(chunk);
        if index < self.dynamic_captures.len() {
            self.dynamic_captures[index] = Vec::new();
        } else {
            self.dynamic_captures.push(Vec::new());
        }
        index
    }
}

impl Heap {
    /// Whether a write to `key` on a function may change it. `name` and `length`
    /// are read-only unless defined writable; any other key is writable.
    pub fn function_prop_writable(&self, dynamic: bool, index: usize, key: &str) -> bool {
        if key != "name" && key != "length" {
            return true;
        }
        let Some(holder) = self.function_object(dynamic, index) else {
            // Nothing stored yet: the implicit `name`/`length` are read-only.
            return false;
        };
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
        self.dynamic_chunks.get(index)?.declared_name().map(|name| Value::String(JsStr::from(name)))
    }
}
