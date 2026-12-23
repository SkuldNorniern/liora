//! The mark phase of the collector (see docs/liora/gc.md). It finds the values
//! reachable from the roots and counts them; it frees nothing yet.
//!
//! Roots are the heap's own tables (global object, intrinsic prototypes,
//! captures, generator and promise state, the job queue), the values the
//! embedder rooted with `Realm::root`, and the caller's extra roots (the
//! interpreter's stack and frames). Each marked value is visited once.

use super::Heap;
use crate::runtime::Value;
use std::collections::HashSet;

/// A value the embedder keeps alive across script runs (`Realm::root`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RootId(pub(crate) u64);

/// What one mark pass found.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MarkStats {
    pub objects: usize,
    pub arrays: usize,
    pub collections: usize,
    pub total_objects: usize,
    pub total_arrays: usize,
    /// Approximate bytes of the live objects, arrays and collections.
    pub live_bytes: usize,
    /// Approximate bytes ever allocated (`Heap::allocated_bytes`).
    pub allocated_bytes: usize,
}

#[derive(Default)]
struct Marker {
    objects: HashSet<usize>,
    arrays: HashSet<usize>,
    collections: HashSet<usize>,
    promises: HashSet<usize>,
    generators: HashSet<usize>,
    work: Vec<Value>,
}

impl Heap {
    /// Keeps `value` alive until `unroot`; returns the handle to unroot it with.
    pub fn add_root(&mut self, value: &Value) -> RootId {
        let id = self.next_root;
        self.next_root += 1;
        self.roots.insert(id, value.clone());
        RootId(id)
    }

    /// Releases a root made by `add_root`; unknown ids are ignored.
    pub fn remove_root(&mut self, id: RootId) {
        self.roots.remove(&id.0);
    }

    /// Marks everything reachable from the heap's roots, the rooted values and
    /// `extra` (the caller's live values, such as an interpreter's stack).
    pub fn mark_live(&self, extra: &[Value]) -> MarkStats {
        let mut marker = Marker::default();
        self.push_heap_roots(&mut marker);
        marker.work.extend(self.roots.values().cloned());
        marker.work.extend(extra.iter().cloned());
        while let Some(value) = marker.work.pop() {
            self.visit(&value, &mut marker);
        }
        let live_bytes = marker.objects.iter().map(|&id| self.object_bytes(id)).sum::<usize>()
            + marker.arrays.iter().map(|&id| self.array_bytes(id)).sum::<usize>()
            + marker.collections.len() * Self::OBJECT_BYTES;
        MarkStats {
            objects: marker.objects.len(),
            arrays: marker.arrays.len(),
            collections: marker.collections.len(),
            total_objects: self.objects.len(),
            total_arrays: self.arrays.len(),
            live_bytes,
            allocated_bytes: self.allocated_bytes(),
        }
    }

    /// The tables the heap itself keeps alive: the global object, intrinsic
    /// prototypes, captured variables, generator and promise state and the job queue.
    fn push_heap_roots(&self, marker: &mut Marker) {
        let ids = [
            Some(self.global_object_id),
            self.object_prototype_id,
            self.array_prototype_id,
            self.generator_prototype_id,
            self.array_buffer_prototype_id,
            self.typed_array_constructor_id,
            self.typed_array_prototype_id,
            self.regexp_prototype_id,
            self.data_view_prototype_id,
            self.is_html_dda_object_id,
        ];
        for id in ids.into_iter().flatten().chain(self.typed_prototypes.iter().chain(&self.iterator_prototypes).flatten().copied()) {
            marker.work.push(Value::Object(id));
        }
        marker.work.extend(self.exotic_prototypes.values().map(|&id| Value::Object(id)));
        marker.work.extend(self.intrinsics.values().map(|&id| Value::Object(id)));
        marker.work.extend(self.wrapped_primitives.values().cloned());
        marker.work.extend(self.eval_scope_bindings.iter().map(|(_, value)| value.clone()));
        marker.work.extend(self.capture_cells.iter().cloned());
        for captures in &self.dynamic_captures {
            marker.work.extend(captures.iter().map(|capture| capture.value.clone()));
        }
        for generator in &self.generator_states {
            marker.work.extend(generator.locals.iter().cloned());
            marker.work.extend(generator.operand_stack.iter().cloned());
            marker.work.push(generator.this_value.clone());
        }
        for job in &self.jobs {
            match job {
                crate::runtime::Job::Reaction { reaction, argument } => {
                    marker.work.push(reaction.handler.clone());
                    marker.work.push(argument.clone());
                }
                crate::runtime::Job::ResolveThenable { thenable, then, .. } => {
                    marker.work.push(thenable.clone());
                    marker.work.push(then.clone());
                }
                crate::runtime::Job::Callback { callback } => marker.work.push(callback.clone()),
            }
        }
        for event in &self.rejection_events {
            match event {
                crate::runtime::RejectionEvent::Unhandled { promise, reason } => {
                    marker.work.push(promise.clone());
                    marker.work.push(reason.clone());
                }
                crate::runtime::RejectionEvent::Handled { promise } => marker.work.push(promise.clone()),
            }
        }
        if let Some(target) = &self.pending_construct_target {
            marker.work.push(target.clone());
        }
    }

    fn visit(&self, value: &Value, marker: &mut Marker) {
        if let Some(own) = self.exotic_object(value) {
            marker.work.push(Value::Object(own));
        }
        match value {
            Value::Object(id) => self.visit_object(*id, marker),
            Value::Array(id) => {
                if marker.arrays.insert(*id) {
                    if let Some(elements) = self.arrays.get(*id) {
                        marker.work.extend(elements.iter().cloned());
                    }
                    if let Some(props) = self.array_props.get(*id) {
                        marker.work.extend(props.values().cloned());
                    }
                }
            }
            Value::Map(id) | Value::Set(id) => {
                if marker.collections.insert(*id) {
                    let table = if matches!(value, Value::Map(_)) { self.maps.get(*id) } else { self.sets.get(*id) };
                    if let Some(table) = table {
                        for (key, entry) in table.iter() {
                            marker.work.push(key.clone());
                            marker.work.push(entry.clone());
                        }
                    }
                }
            }
            Value::Function(index) => {
                if let Some(holder) = self.function_object(false, *index) {
                    self.visit_object(holder, marker);
                }
            }
            Value::DynamicFunction(index) => {
                if let Some(holder) = self.function_object(true, *index) {
                    self.visit_object(holder, marker);
                }
                if let Some(captures) = self.dynamic_captures.get(*index) {
                    marker.work.extend(captures.iter().map(|capture| capture.value.clone()));
                }
            }
            Value::BoundBuiltin(_, bound, _) => marker.work.push((**bound).clone()),
            Value::BoundFunction(bound) => {
                marker.work.push(bound.target.clone());
                marker.work.push(bound.this.clone());
                marker.work.extend(bound.args.iter().cloned());
            }
            Value::Promise(id) => {
                if marker.promises.insert(*id)
                    && let Some(record) = self.promises.get(*id)
                {
                    use crate::runtime::PromiseState;
                    match &record.state {
                        PromiseState::Fulfilled(v) | PromiseState::Rejected(v) => marker.work.push(v.clone()),
                        PromiseState::Pending => {}
                    }
                    for reaction in record.fulfill_reactions.iter().chain(record.reject_reactions.iter()) {
                        marker.work.push(reaction.handler.clone());
                    }
                }
            }
            Value::Generator(id) => {
                if marker.generators.insert(*id)
                    && let Some(generator) = self.generator_states.get(*id)
                {
                    marker.work.extend(generator.locals.iter().cloned());
                    marker.work.extend(generator.operand_stack.iter().cloned());
                    marker.work.push(generator.this_value.clone());
                }
            }
            Value::Undefined
            | Value::Null
            | Value::Bool(_)
            | Value::Int(_)
            | Value::Number(_)
            | Value::BigInt(_)
            | Value::String(_)
            | Value::Symbol(_)
            | Value::Date(_)
            | Value::Builtin(_) => {}
        }
    }

    fn visit_object(&self, id: usize, marker: &mut Marker) {
        if !marker.objects.insert(id) {
            return;
        }
        if let Some(object) = self.objects.get(id) {
            marker.work.extend(object.props.values().cloned());
            if let Some(prototype) = object.prototype {
                marker.work.push(Value::Object(prototype));
            }
        }
        if let Some(walk) = self.iterators.get(&id).and_then(|iterator| iterator.walk.clone()) {
            use crate::runtime::builtins::iterator::Walk;
            marker.work.push(match walk {
                Walk::Indexed(value) => value,
                Walk::Text(_) => Value::Undefined,
                Walk::Map(map) => Value::Map(map),
                Walk::Set(set) => Value::Set(set),
                Walk::Ready(array) => Value::Array(array),
            });
        }
        if let Some(accessors) = self.js_accessors.get(&id) {
            for key in accessors.keys() {
                if let Some((get, set)) = accessors.get(key) {
                    marker.work.push(get.clone());
                    marker.work.push(set.clone());
                }
            }
        }
    }

    fn object_bytes(&self, id: usize) -> usize {
        self.objects.get(id).map_or(0, |object| Self::OBJECT_BYTES + object.props.len() * Self::PROP_BYTES)
    }

    fn array_bytes(&self, id: usize) -> usize {
        self.arrays.get(id).map_or(0, |elements| Self::OBJECT_BYTES + elements.len() * Self::ELEMENT_BYTES)
    }
}
