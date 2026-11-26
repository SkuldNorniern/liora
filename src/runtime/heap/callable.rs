use super::Heap;
use crate::ir::bytecode::BytecodeChunk;
use crate::runtime::{DynamicCapture, Value};
use std::collections::HashMap;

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

    pub fn set_eval_outer_chunks(&mut self, chunks: &[BytecodeChunk]) {
        self.eval_outer_chunks = chunks.to_vec();
    }

    pub fn clear_eval_outer_chunks(&mut self) {
        self.eval_outer_chunks.clear();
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
        self.dynamic_chunks.push(chunk);
        if dynamic_function_index < self.dynamic_captures.len() {
            self.dynamic_captures[dynamic_function_index] = captures;
        } else {
            self.dynamic_captures.push(captures);
        }
        dynamic_function_index
    }

    /// The cell for local `slot` of live frame `frame_id`, made on first use
    /// with `value`.
    pub(crate) fn capture_cell_for(&mut self, frame_id: usize, frame_index: usize, slot: u32, value: Value) -> usize {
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

    pub fn get_function_prop(&self, func_index: usize, key: &str) -> Value {
        self.function_props
            .get(&func_index)
            .and_then(|properties| properties.get(key).cloned())
            .unwrap_or(Value::Undefined)
    }

    pub fn set_function_prop(&mut self, func_index: usize, key: &str, value: Value) {
        let properties = self.function_props.entry(func_index).or_default();
        if key == "name" && properties.contains_key("name") {
            return;
        }
        properties.insert(key.to_string(), value);
    }

    pub fn ensure_function_prototype(&mut self, func_index: usize) -> usize {
        if let Value::Object(prototype_id) = self.get_function_prop(func_index, "prototype") {
            return prototype_id;
        }
        let prototype_id = self.alloc_object();
        self.set_prop(prototype_id, "constructor", Value::Function(func_index));
        self.set_function_prop(func_index, "prototype", Value::Object(prototype_id));
        prototype_id
    }

    pub fn get_dynamic_function_prop(&self, dynamic_function_index: usize, key: &str) -> Value {
        self.dynamic_function_props
            .get(dynamic_function_index)
            .and_then(|properties| properties.get(key).cloned())
            .unwrap_or(Value::Undefined)
    }

    pub fn set_dynamic_function_prop(
        &mut self,
        dynamic_function_index: usize,
        key: &str,
        value: Value,
    ) {
        if dynamic_function_index >= self.dynamic_function_props.len() {
            self.dynamic_function_props
                .resize_with(dynamic_function_index + 1, HashMap::new);
        }
        self.dynamic_function_props[dynamic_function_index].insert(key.to_string(), value);
    }

    pub fn ensure_dynamic_function_prototype(&mut self, dynamic_function_index: usize) -> usize {
        if let Value::Object(prototype_id) =
            self.get_dynamic_function_prop(dynamic_function_index, "prototype")
        {
            return prototype_id;
        }
        let prototype_id = self.alloc_object();
        self.set_prop(
            prototype_id,
            "constructor",
            Value::DynamicFunction(dynamic_function_index),
        );
        self.set_dynamic_function_prop(
            dynamic_function_index,
            "prototype",
            Value::Object(prototype_id),
        );
        prototype_id
    }

    pub fn function_has_own_property(&self, function_index: usize, key: &str) -> bool {
        self.function_props
            .get(&function_index)
            .map(|properties| properties.contains_key(key))
            .unwrap_or(false)
    }

    pub fn function_keys(&self, function_index: usize) -> Vec<String> {
        self.function_props
            .get(&function_index)
            .map(|properties| properties.keys().cloned().collect())
            .unwrap_or_default()
    }

    pub fn delete_function_prop(&mut self, function_index: usize, key: &str) {
        if let Some(properties) = self.function_props.get_mut(&function_index) {
            properties.remove(key);
        }
    }
}
