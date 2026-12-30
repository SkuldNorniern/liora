//! The collector: a mark and sweep over the heap's tables (see docs/liora/gc.md).
//!
//! It runs between scripts (`Realm::collect`), or between two instructions of a
//! script no native code waits for. So every live value is reachable from the
//! heap's own tables, the running script's stack (`Heap::running`), the values
//! the embedder rooted, and what the embedder names while marking.
//! Freed slots keep their index and are handed out again: nothing moves.

use super::Heap;
use super::property_map::PropertyMap;
use super::subclass::ExoticKey;
use crate::ir::bytecode::{BytecodeChunk, ConstEntry};
use crate::runtime::{GeneratorState, Job, PromiseState, Reaction, RejectionEvent, Value};
use crate::fast_hash::HashSet;

/// A value the embedder keeps alive across script runs (`Realm::root`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RootId(pub(crate) u64);

/// What one collection found.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct GcStats {
    /// Live objects, and object slots in use before the sweep.
    pub objects: usize,
    pub total_objects: usize,
    pub arrays: usize,
    pub total_arrays: usize,
    /// Approximate bytes before and after.
    pub bytes_before: usize,
    pub bytes_after: usize,
}

/// A set of slot indices.
#[derive(Default)]
struct Bits(Vec<u64>);

impl Bits {
    /// Adds `index`; false when it was there.
    #[inline]
    fn insert(&mut self, index: usize) -> bool {
        let (word, bit) = (index / 64, 1u64 << (index % 64));
        if word >= self.0.len() {
            self.0.resize(word + 1, 0);
        }
        let new = self.0[word] & bit == 0;
        self.0[word] |= bit;
        new
    }

    #[inline]
    fn has(&self, index: usize) -> bool {
        self.0.get(index / 64).is_some_and(|word| word & (1 << (index % 64)) != 0)
    }

    fn len(&self) -> usize {
        self.0.iter().map(|word| word.count_ones() as usize).sum()
    }

    fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().enumerate().flat_map(|(at, &word)| {
            let mut word = word;
            std::iter::from_fn(move || {
                if word == 0 {
                    return None;
                }
                let bit = word.trailing_zeros() as usize;
                word &= word - 1;
                Some(at * 64 + bit)
            })
        })
    }

    /// The highest index in the set.
    fn last(&self) -> Option<usize> {
        let word = self.0.iter().rposition(|word| *word != 0)?;
        Some(word * 64 + 63 - self.0[word].leading_zeros() as usize)
    }
}

/// The values found alive so far.
#[derive(Default)]
pub struct Marks {
    objects: Bits,
    arrays: Bits,
    maps: Bits,
    sets: Bits,
    dates: Bits,
    promises: Bits,
    generators: Bits,
    functions: Bits,
    cells: Bits,
    /// Weak maps reached and not yet read, whose values live only as long as their keys.
    weak_maps: Vec<usize>,
    /// Values of weak map entries whose key was not reached yet, by key.
    waiting: crate::fast_hash::HashMap<(u8, usize), Vec<Value>>,
    /// The same for keys that are not one slot (bound functions): looked at again each round.
    waiting_other: Vec<(Value, Value)>,
    /// Code whose constants were looked through, by address.
    chunks: HashSet<*const BytecodeChunk>,
    work: Vec<Item>,
    /// What the live objects and arrays take.
    bytes: Bytes,
}

/// A reached value waiting to be followed. Objects and arrays are marked when queued.
enum Item {
    Object(usize),
    Array(usize),
    Other(Value),
}

impl Marks {
    /// Whether the value was reached. One that is not in the heap always is.
    pub fn is_live(&self, value: &Value) -> bool {
        match value {
            Value::Object(id) => self.objects.has(*id),
            Value::Array(id) => self.arrays.has(*id),
            Value::Map(id) => self.maps.has(*id),
            Value::Set(id) => self.sets.has(*id),
            Value::Date(id) => self.dates.has(*id),
            Value::Promise(id) => self.promises.has(*id),
            Value::Generator(id) => self.generators.has(*id),
            Value::DynamicFunction(index) => self.functions.has(*index),
            Value::BoundFunction(bound) => {
                self.objects.has(bound.object) && self.is_live(&bound.target) && self.is_live(&bound.this) && bound.args.iter().all(|arg| self.is_live(arg))
            }
            Value::BoundBuiltin(_, _, bound) => self.is_live(bound),
            _ => true,
        }
    }

    /// Whether an object of this id was reached.
    pub fn is_object_live(&self, id: usize) -> bool {
        self.objects.has(id)
    }

    fn is_key_live(&self, (kind, id): ExoticKey) -> bool {
        match kind {
            0 => self.arrays.has(id),
            1 => self.maps.has(id),
            2 => self.sets.has(id),
            3 => self.dates.has(id),
            4 => self.promises.has(id),
            _ => self.generators.has(id),
        }
    }

    /// Which slot a key lives in, when it is only one.
    fn slot_of(value: &Value) -> Option<(u8, usize)> {
        Some(match value {
            Value::Array(id) => (0, *id),
            Value::Map(id) => (1, *id),
            Value::Set(id) => (2, *id),
            Value::Date(id) => (3, *id),
            Value::Promise(id) => (4, *id),
            Value::Generator(id) => (5, *id),
            Value::Object(id) => (6, *id),
            Value::DynamicFunction(index) => (7, *index),
            _ => return None,
        })
    }

    /// Frees the values that waited for `slot` to be reached.
    #[inline]
    fn reached(&mut self, slot: (u8, usize)) {
        if self.waiting.is_empty() {
            return;
        }
        if let Some(values) = self.waiting.remove(&slot) {
            for value in &values {
                self.push(value);
            }
        }
    }

    /// Queues a value to be followed, unless there is nothing behind it.
    #[inline]
    fn push(&mut self, value: &Value) {
        match value {
            Value::Undefined
            | Value::Null
            | Value::Bool(_)
            | Value::Int(_)
            | Value::Number(_)
            | Value::BigInt(_)
            | Value::String(_)
            | Value::Symbol(_)
            | Value::Builtin(_) => {}
            Value::Object(id) => {
                if self.objects.insert(*id) {
                    self.reached((6, *id));
                    self.work.push(Item::Object(*id));
                }
            }
            Value::Array(id) => {
                if self.arrays.insert(*id) {
                    self.reached((0, *id));
                    self.work.push(Item::Array(*id));
                }
            }
            Value::DynamicFunction(index) if self.functions.has(*index) => {}
            other => self.work.push(Item::Other(other.clone())),
        }
    }
}

/// What the embedder adds while marking: called when nothing is left to
/// follow, it returns further live values, and none once it has no more.
pub type MoreRoots<'a> = &'a mut dyn FnMut(&Marks) -> Vec<Value>;

/// Free slots as runs of neighbours, the lowest last. After a large collection most of a table can
/// be free, and one number for each slot would take a good part of what was won.
#[derive(Debug, Default)]
pub(super) struct FreeSlots {
    /// First slot and count.
    runs: Vec<(u32, u32)>,
    count: usize,
}

impl FreeSlots {
    pub(super) fn len(&self) -> usize {
        self.count
    }

    /// The slots below `limit` as a set.
    fn bits(&self, limit: usize) -> Bits {
        let mut bits = Bits(vec![0; limit.div_ceil(64)]);
        for &(first, count) in &self.runs {
            let (first, end) = (first as usize, (first as usize + count as usize).min(limit));
            for index in first..end {
                bits.0[index / 64] |= 1 << (index % 64);
            }
        }
        bits
    }

    /// Adds a slot below all the others.
    fn add_below(&mut self, slot: usize) {
        let slot = u32::try_from(slot).expect("slot");
        self.count += 1;
        match self.runs.last_mut() {
            Some((first, count)) if *first == slot + 1 => (*first, *count) = (slot, *count + 1),
            _ => self.runs.push((slot, 1)),
        }
    }

    /// Takes the lowest slot.
    #[inline]
    pub(super) fn pop(&mut self) -> Option<usize> {
        let (first, count) = self.runs.last_mut()?;
        let slot = *first as usize;
        self.count -= 1;
        if *count == 1 {
            self.runs.pop();
        } else {
            (*first, *count) = (*first + 1, *count - 1);
        }
        Some(slot)
    }
}

/// Slots freed by the last collection, handed out before new ones.
#[derive(Debug, Default)]
pub(super) struct Free {
    pub(super) objects: FreeSlots,
    pub(super) arrays: FreeSlots,
    pub(super) maps: FreeSlots,
    pub(super) sets: FreeSlots,
    pub(super) dates: FreeSlots,
    pub(super) promises: FreeSlots,
    pub(super) generators: FreeSlots,
    pub(super) functions: FreeSlots,
    pub(super) cells: FreeSlots,
}

/// Bytes a heap may allocate between two collections, at least.
const MIN_GROWTH: usize = 32 << 20;

/// Slots a table keeps when swept: about as many as fill up before the next collection.
const SPARE_SLOTS: usize = MIN_GROWTH / Heap::OBJECT_BYTES;

impl Heap {
    /// Keeps `value` alive until `remove_root`; returns the handle to release it with.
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

    /// Object slots made so far, used or free.
    #[cfg(test)]
    pub(crate) fn objects_in_use(&self) -> usize {
        self.objects.len()
    }

    /// Whether enough was allocated since the last collection to make one worth its time.
    /// Lists values a builtin keeps in its own variables while it runs script, for the collections
    /// of that script. Only a builtin the interpreter marked as starting a nested run may call this.
    pub(crate) fn hold_outer(&mut self, values: impl IntoIterator<Item = Value>) {
        if let Some(outer) = self.outer_roots.last_mut() {
            outer.values.extend(values);
        }
    }

    pub fn wants_collection(&self) -> bool {
        self.mem_bytes > self.live_bytes + self.live_bytes.max(MIN_GROWTH)
    }

    /// Whether the script is about to be told that memory is out.
    pub(crate) fn nears_limit(&self) -> bool {
        self.over_limit() && !self.oom_signalled
    }

    /// Enough for a collection under test, where they are to come often.
    pub(crate) fn grew_a_little(&self) -> bool {
        self.mem_bytes > self.live_bytes + self.live_bytes / 8 + (1 << 12)
    }

    /// Frees every value that nothing can reach. A running script must have its values in
    /// `running`; `HostHooks::collect` is called with them there.
    pub fn collect(&mut self, more: MoreRoots<'_>) -> GcStats {
        self.collections += 1;
        self.native_then = None;
        let mut marks = self.mark(more);
        let bytes = std::mem::take(&mut marks.bytes);
        let stats = self.sweep(&marks, bytes);
        super::property_map::prune_key_tables();
        crate::runtime::heap::shapes::prune_names();
        stats
    }

    /// Everything reachable from the heap's roots, the rooted values and `more`.
    pub(crate) fn mark(&self, more: MoreRoots<'_>) -> Marks {
        let mut marks = Marks::default();
        self.mark_roots(&mut marks);
        loop {
            while let Some(item) = marks.work.pop() {
                match item {
                    Item::Object(id) => self.visit_object(id, &mut marks),
                    Item::Array(id) => self.visit_array(id, &mut marks),
                    Item::Other(value) => self.visit(&value, &mut marks),
                }
            }
            self.mark_weak_values(&mut marks);
            if !marks.work.is_empty() {
                continue;
            }
            for value in more(&marks).iter().filter(|value| !marks.is_live(value)).cloned().collect::<Vec<_>>() {
                marks.push(&value);
            }
            if marks.work.is_empty() {
                return marks;
            }
        }
    }

    /// The values of weak maps whose keys are alive.
    fn mark_weak_values(&self, marks: &mut Marks) {
        for map in std::mem::take(&mut marks.weak_maps) {
            let Some(table) = self.maps.get(map) else { continue };
            for (key, value) in table.iter() {
                match Marks::slot_of(key) {
                    Some(slot) => {
                        if marks.is_live(key) {
                            marks.push(value);
                        } else {
                            marks.waiting.entry(slot).or_default().push(value.clone());
                        }
                    }
                    None if marks.is_live(key) => marks.push(value),
                    None => marks.waiting_other.push((key.clone(), value.clone())),
                }
            }
        }
        let other = std::mem::take(&mut marks.waiting_other);
        for (key, value) in other {
            if marks.is_live(&key) {
                marks.push(&value);
            } else {
                marks.waiting_other.push((key, value));
            }
        }
    }

    fn mark_roots(&self, marks: &mut Marks) {
        let realms = std::iter::once(&self.realm).chain(self.parked.iter().flatten().map(|realm| &**realm));
        let intrinsic = realms.flat_map(|realm| realm.roots()).chain(self.is_html_dda_object_id).chain(self.array_prototype_id);
        let holders = self.function_objects.iter().filter(|((dynamic, _), _)| !dynamic).map(|(_, id)| *id);
        let lists = self.list_prototypes.iter().copied();
        let buffers = self.wasm.memories.iter().map(|memory| memory.buffer);
        for id in intrinsic.chain(holders).chain(lists).chain(buffers) {
            marks.push(&Value::Object(id));
        }
        self.parked.iter().flatten().map(|realm| &**realm).chain([&self.realm]).filter_map(|realm| realm.wrap_value.as_ref()).for_each(|value| marks.push(value));
        self.agent.iter().flat_map(|local| local.roots()).for_each(|value| marks.push(&value));
        self.template_strings.values().chain(self.roots.values()).chain(&self.running).for_each(|value| marks.push(value));
        self.eval_scope_bindings.iter().for_each(|(_, value)| marks.push(value));
        for job in &self.jobs {
            match job {
                Job::Reaction { reaction, argument } => {
                    push_reaction(reaction, marks);
                    marks.push(argument);
                }
                Job::ResolveThenable { promise, thenable, then } => {
                    marks.push(&Value::Promise(*promise));
                    marks.push(thenable);
                    marks.push(then);
                }
                Job::ReadThen { promise, thenable, callee, args } => {
                    marks.push(&Value::Promise(*promise));
                    marks.push(thenable);
                    marks.push(callee);
                    for arg in args {
                        marks.push(arg);
                    }
                }
                Job::Callback { callback } => marks.push(callback),
            }
        }
        for event in &self.rejection_events {
            match event {
                RejectionEvent::Unhandled { promise, reason } => {
                    marks.push(promise);
                    marks.push(reason);
                }
                RejectionEvent::Handled { promise } => marks.push(promise),
            }
        }
        for target in [&self.pending_construct_target, &self.collection_target, &self.prefetched_prototype].into_iter().flatten() {
            marks.push(target);
        }
    }

    fn visit(&self, value: &Value, marks: &mut Marks) {
        let new = match value {
            Value::Object(id) => return marks.push(&Value::Object(*id)),
            Value::Array(id) => return marks.push(&Value::Array(*id)),
            Value::Map(id) => marks.maps.insert(*id),
            Value::Set(id) => marks.sets.insert(*id),
            Value::Date(id) => marks.dates.insert(*id),
            Value::Promise(id) => marks.promises.insert(*id),
            Value::Generator(id) => marks.generators.insert(*id),
            Value::DynamicFunction(index) => return self.visit_function(*index, marks),
            Value::Cell(cell) => return self.visit_cell(*cell, marks),
            // The holders of the program's own functions are roots.
            Value::Function(_) => return,
            Value::BoundBuiltin(_, _, bound) => return marks.push(bound),
            Value::BoundFunction(bound) => {
                marks.push(&Value::Object(bound.object));
                marks.push(&bound.target);
                marks.push(&bound.this);
                return bound.args.iter().for_each(|arg| marks.push(arg));
            }
            _ => return,
        };
        if !new {
            return;
        }
        if let Some(slot) = Marks::slot_of(value) {
            marks.reached(slot);
        }
        self.visit_exotic(value, marks);
        match value {
            Value::Map(id) => match self.maps.get(*id) {
                Some(table) if table.weak => marks.weak_maps.push(*id),
                Some(table) => {
                    for (key, value) in table.iter() {
                        marks.push(key);
                        marks.push(value);
                    }
                }
                None => {}
            },
            Value::Set(id) => {
                if let Some(table) = self.sets.get(*id).filter(|table| !table.weak) {
                    table.iter().for_each(|(key, _)| marks.push(key));
                }
            }
            Value::Promise(id) => {
                if let Some(record) = self.promises.get(*id) {
                    if let PromiseState::Fulfilled(value) | PromiseState::Rejected(value) = &record.state {
                        marks.push(value);
                    }
                    record.fulfill_reactions.iter().chain(&record.reject_reactions).for_each(|reaction| push_reaction(reaction, marks));
                }
            }
            Value::Generator(id) => {
                if let Some(state) = self.generator_states.get(*id) {
                    self.visit_generator(state, marks);
                }
            }
            _ => {}
        }
    }

    fn visit_exotic(&self, value: &Value, marks: &mut Marks) {
        if self.exotic_prototypes.is_empty() && self.exotic_objects.is_empty() {
            return;
        }
        if let Some(key) = super::subclass::exotic_key(value) {
            for table in [&self.exotic_prototypes, &self.exotic_objects] {
                if let Some(id) = table.get(&key) {
                    marks.push(&Value::Object(*id));
                }
            }
        }
    }

    fn visit_array(&self, id: usize, marks: &mut Marks) {
        self.visit_exotic(&Value::Array(id), marks);
        if let Some(elements) = self.arrays.get(id) {
            marks.bytes.add(Self::OBJECT_BYTES + elements.len() * Self::ELEMENT_BYTES);
            elements.iter().for_each(|element| {
                marks.bytes.add_text(element);
                marks.push(element);
            });
        }
        if !self.array_attrs.is_empty()
            && let Some(attrs) = self.array_attrs.get(&id)
        {
            attrs.accessors.values().for_each(|(get, set)| {
                marks.push(get);
                marks.push(set);
            });
        }
        if let Some(holder) = self.array_accessor_holder(id) {
            marks.push(&Value::Object(holder));
        }
        if !self.array_props.is_empty()
            && let Some(props) = self.array_props.get(&id)
        {
            marks.bytes.add(props.len() * Self::PROP_BYTES);
            props.values().for_each(|value| marks.push(value));
        }
    }

    fn visit_generator(&self, state: &GeneratorState, marks: &mut Marks) {
        state.locals.iter().chain(&state.operand_stack).for_each(|value| marks.push(value));
        marks.push(&state.this_value);
        if let Some(held) = &state.held {
            marks.push(held);
        }
        if let Some(prototype) = state.prototype {
            marks.push(&Value::Object(prototype));
        }
        if let Some(promise) = state.async_promise {
            marks.push(&Value::Promise(promise));
        }
        if state.is_dynamic {
            marks.push(&Value::DynamicFunction(state.dyn_index));
        }
        if let Some(function) = state.dynamic_function_id {
            marks.push(&Value::DynamicFunction(function));
        }
        for request in state.async_requests.iter().flatten() {
            marks.push(&request.value);
            marks.push(&Value::Promise(request.promise));
        }
        push_constants(&state.chunk, marks);
    }

    fn visit_function(&self, index: usize, marks: &mut Marks) {
        if !marks.functions.insert(index) {
            return;
        }
        marks.reached((7, index));
        if let Some(holder) = self.function_object(true, index) {
            marks.push(&Value::Object(holder));
        }
        for &cell in self.dynamic_captures.get(index).into_iter().flat_map(|cells| cells.iter()) {
            self.visit_cell(cell as usize, marks);
        }
        if let Some(chunk) = self.dynamic_chunks.get(index)
            && marks.chunks.insert(std::rc::Rc::as_ptr(chunk))
        {
            push_constants(chunk, marks);
        }
    }

    fn visit_cell(&self, cell: usize, marks: &mut Marks) {
        if marks.cells.insert(cell)
            && let Some(value) = self.capture_cells.get(cell)
        {
            marks.push(value);
        }
    }

    fn visit_object(&self, id: usize, marks: &mut Marks) {
        if let Some(object) = self.objects.get(id) {
            marks.bytes.add(Self::OBJECT_BYTES + object.props.len() * Self::PROP_BYTES);
            object.props.values().for_each(|value| {
                marks.bytes.add_text(value);
                marks.push(value);
            });
            if let Some(prototype) = object.prototype.id() {
                marks.push(&Value::Object(prototype));
            }
        }
        if self.has_object_extras() {
            self.visit_extras(id, marks);
        }
    }

    fn has_object_extras(&self) -> bool {
        !(self.iterators.is_empty()
            && self.js_accessors.is_empty()
            && self.wrapped_primitives.is_empty()
            && self.array_standins.is_empty()
            && self.typed_views.is_empty()
            && self.data_views.is_empty())
    }

    fn visit_extras(&self, id: usize, marks: &mut Marks) {
        if let Some(walk) = self.iterators.get(&id).and_then(|iterator| iterator.walk.as_ref()) {
            use crate::runtime::builtins::iterator::Walk;
            match walk {
                Walk::Indexed(value) => marks.push(value),
                Walk::Text(_) => {}
                Walk::Map(map) => marks.push(&Value::Map(*map)),
                Walk::Set(set) => marks.push(&Value::Set(*set)),
                Walk::Ready(array) => marks.push(&Value::Array(*array)),
                Walk::Matches { matcher, .. } => marks.push(&Value::Object(*matcher)),
            }
        }
        if let Some(accessors) = self.js_accessors.get(&id) {
            for (get, set) in accessors.keys().filter_map(|key| accessors.get(key)) {
                marks.push(get);
                marks.push(set);
            }
        }
        if let Some(value) = self.wrapped_primitives.get(&id) {
            marks.push(value);
        }
        if let Some(array) = self.array_standins.get(&id) {
            marks.push(&Value::Array(*array));
        }
        let views = self.typed_views.get(&id).map(|view| view.buffer);
        for buffer in views.into_iter().chain(self.data_views.get(&id).map(|view| view.buffer)) {
            marks.push(&Value::Object(buffer));
        }
    }

    /// Empties the slots that were not marked and drops what the side tables keep for them.
    fn sweep(&mut self, marks: &Marks, mut bytes: Bytes) -> GcStats {
        let mut stats = GcStats {
            objects: marks.objects.len(),
            total_objects: self.objects.len() - self.free.objects.len(),
            arrays: marks.arrays.len(),
            total_arrays: self.arrays.len() - self.free.arrays.len(),
            bytes_before: self.mem_bytes,
            bytes_after: 0,
        };
        // Tables with a walk in progress keep their holes: the walk counts them.
        let (mut walked_maps, mut walked_sets) = (Bits::default(), Bits::default());
        for value in &self.walked {
            match value {
                Value::Map(map) => walked_maps.insert(*map),
                Value::Set(set) => walked_sets.insert(*set),
                _ => false,
            };
        }
        self.released.clear();
        self.iterator_epoch += 1;
        self.iterators.retain(|id, _| marks.objects.has(*id));
        for realm in std::iter::once(&mut self.realm).chain(self.parked.iter_mut().flatten().map(|realm| &mut **realm)) {
            realm.legacy_regexp.internal.retain(|id| marks.objects.has(*id));
        }
        for walk in self.iterators.values().filter_map(|iterator| iterator.walk.as_ref()) {
            use crate::runtime::builtins::iterator::Walk;
            match walk {
                Walk::Map(map) => walked_maps.insert(*map),
                Walk::Set(set) => walked_sets.insert(*set),
                _ => false,
            };
        }

        let empty_object = super::HeapObject::empty;
        let freed_object = || {
            let mut object = empty_object();
            object.props.insert("\u{1}freed", Value::Bool(true));
            object.extensible = false;
            Some(object)
        };
        self.free.objects = sweep_with(&mut self.objects, &marks.objects, &self.free.objects, |object| {
            object.props.fit();
        }, empty_object, freed_object);
        self.free.arrays = sweep_with(&mut self.arrays, &marks.arrays, &self.free.arrays, |elements| {
            fit(elements);
        }, Vec::new, || Some(vec![Value::String("\u{1}freed".into())]));
        self.array_props.retain(|id, props| {
            let live = marks.arrays.has(*id);
            if live {
                props.fit();
            }
            live
        });
        for (tables, live, walked, free) in [
            (&mut self.maps, &marks.maps, &walked_maps, &mut self.free.maps),
            (&mut self.sets, &marks.sets, &walked_sets, &mut self.free.sets),
        ] {
            let count = tables.len();
            for id in live.iter().take_while(|id| *id < count) {
                let table = &mut tables[id];
                if table.weak {
                    table.retain(|key| marks.is_live(key));
                }
                if !walked.has(id) {
                    table.compact();
                }
            }
            *free = sweep_slots(tables, live, free, |table| bytes.add(Self::OBJECT_BYTES + table.size() * 2 * Self::ELEMENT_BYTES), Default::default);
        }
        self.free.dates = sweep_slots(&mut self.dates, &marks.dates, &self.free.dates, |_| {}, || 0.0);
        self.free.promises = sweep_slots(&mut self.promises, &marks.promises, &self.free.promises, |_| bytes.add(Self::PROMISE_BYTES), Default::default);
        self.free.generators = sweep_slots(&mut self.generator_states, &marks.generators, &self.free.generators, |state| {
            bytes.add(Self::GENERATOR_BYTES + (state.locals.len() + state.operand_stack.len()) * Self::ELEMENT_BYTES);
        }, GeneratorState::finished);
        let no_code = std::rc::Rc::new(BytecodeChunk::default());
        self.free.functions = sweep_slots(&mut self.dynamic_chunks, &marks.functions, &self.free.functions, |_| bytes.add(Self::OBJECT_BYTES), || std::rc::Rc::clone(&no_code));
        sweep_slots(&mut self.dynamic_captures, &marks.functions, &FreeSlots::default(), |captures| bytes.add(captures.len() * Self::CAPTURE_BYTES), Default::default);
        self.free.cells = sweep_slots(&mut self.capture_cells, &marks.cells, &self.free.cells, |_| bytes.add(Self::CAPTURE_CELL_BYTES), || Value::Undefined);

        let live = |id: &usize| marks.objects.has(*id);
        self.host_functions.retain(|id, _| live(id));
        self.array_buffers.retain(|id, _| live(id));
        self.typed_views.retain(|id, _| live(id));
        self.view_epoch += 1;
        self.shadow_realms.retain(|id, _| live(id));
        self.temporal_records.retain(|id, _| live(id));
        self.data_views.retain(|id, _| live(id));
        self.host_accessors.retain(|id, _| live(id));
        self.js_accessors.retain(|id, _| live(id));
        self.accessor_attrs.retain(|id, _| live(id));
        self.error_object_ids.retain(live);
        self.array_standins.retain(|id, _| live(id));
        self.wrapped_primitives.retain(|id, _| live(id));
        self.array_holes.retain(|id, _| marks.arrays.has(*id));
        self.array_extent.retain(|id, _| marks.arrays.has(*id));
        self.array_attrs.retain(|id, _| marks.arrays.has(*id));
        self.array_accessor_holders.retain(|id, _| marks.arrays.has(*id));
        self.function_realms.retain(|index, _| marks.functions.has(*index));
        self.function_objects.retain(|(dynamic, index), _| !dynamic || marks.functions.has(*index));
        self.function_holders.retain(|_, (dynamic, index)| !*dynamic || marks.functions.has(*index));
        self.exotic_prototypes.retain(|key, _| marks.is_key_live(*key));
        self.exotic_objects.retain(|key, _| marks.is_key_live(*key));

        bytes.add(self.array_buffers.values().map(|buffer| buffer.byte_len()).sum());
        bytes.add(self.js_accessors.values().map(|accessors| accessors.keys().count() * Self::ACCESSOR_BYTES).sum());
        // Cached reads name slots that may now hold something else.
        self.shapes.get_mut().clear();
        self.getprop_cache = std::cell::RefCell::new(crate::vm::props::GetPropCache::new());
        self.touch_all_props();
        self.mem_bytes = bytes.total;
        self.live_bytes = bytes.total;
        self.oom_signalled = false;
        stats.bytes_after = bytes.total;
        stats
    }
}

/// Gives back room for more elements when most of it is unused: what lived this long seldom grows.
pub(super) fn fit<T>(elements: &mut Vec<T>) {
    if elements.capacity() >= elements.len() * 2 {
        elements.shrink_to_fit();
    }
}

/// Replaces the slots not in `live` by `empty` ones and returns them; the table ends after its
/// last live slot. `keep` sees each live slot.
fn sweep_slots<T>(slots: &mut Vec<T>, live: &Bits, old: &FreeSlots, mut keep: impl FnMut(&mut T), empty: impl Fn() -> T) -> FreeSlots {
    sweep_with(slots, live, old, keep, empty, || None)
}

/// Whether freed slots are to be filled with a marker, so that a later use of a freed index
/// shows before the slot is handed out again.
fn poisoning() -> bool {
    static POISON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *POISON.get_or_init(|| std::env::var_os("LIORA_GC_STRESS").is_some())
}

/// `sweep_slots`, where `poison` makes the marker for a freed slot when the tool asks for one.
fn sweep_with<T>(slots: &mut Vec<T>, live: &Bits, old: &FreeSlots, mut keep: impl FnMut(&mut T), empty: impl Fn() -> T, poison: impl Fn() -> Option<T>) -> FreeSlots {
    let used = live.last().map_or(0, |last| last + 1).min(slots.len());
    slots.truncate(used);
    if slots.capacity() > used + used / 2 + SPARE_SLOTS {
        slots.shrink_to(used + used / 8 + SPARE_SLOTS);
    }
    let was_free = old.bits(used);
    let mut free = FreeSlots::default();
    for (index, slot) in slots.iter_mut().enumerate().rev() {
        if live.has(index) {
            keep(slot);
        } else {
            if poisoning() {
                *slot = poison().unwrap_or_else(&empty);
            } else if !was_free.has(index) {
                *slot = empty();
            }
            free.add_below(index);
        }
    }
    free
}

fn push_reaction(reaction: &Reaction, marks: &mut Marks) {
    marks.push(&reaction.handler);
    if let Some(promise) = reaction.capability {
        marks.push(&Value::Promise(promise));
    }
    if let Some(generator) = reaction.resume {
        marks.push(&Value::Generator(generator));
    }
}

/// The functions a chunk's code makes closures of.
fn push_constants(chunk: &BytecodeChunk, marks: &mut Marks) {
    for constant in &chunk.constants {
        if let ConstEntry::DynamicFunction(index) = constant {
            marks.push(&Value::DynamicFunction(*index));
        }
    }
}

/// Adds up the live bytes; a long text shared by many values counts once.
#[derive(Default)]
struct Bytes {
    total: usize,
    texts: HashSet<*const u8>,
}

impl Bytes {
    fn add(&mut self, bytes: usize) {
        self.total += bytes;
    }

    fn add_text(&mut self, value: &Value) {
        if let Value::String(text) = value
            && (text.len() < 256 || self.texts.insert(text.as_str().as_ptr()))
        {
            self.total += text.len();
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::realm::probe::run;

    const CHAIN: &str = "const n = 300; let keys = [], maps = []; for (let i = 0; i < n; i++) { keys.push({ i }); maps.push(new WeakMap()); } \
        for (let i = 0; i + 1 < n; i++) maps[i].set(keys[i], { map: maps[i + 1], key: keys[i + 1] }); \
        let at = { map: maps[0], key: keys[0] }; keys = null; maps = null;";

    #[test]
    fn a_chain_of_weak_maps_stays_alive_from_its_head() {
        let body = format!("{CHAIN} for (let i = 0; i < 20000; i++) ({{ a: [i] }}); let c = 0; while (at && at.map) {{ at = at.map.get(at.key); c++; }} return c;");
        assert_eq!(run(&body).0, "300");
    }
}
