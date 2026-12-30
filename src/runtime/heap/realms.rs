//! What each realm of a heap has its own of. The running realm's is held by value; the others wait
//! in a list and take its place when their code runs.

use super::{Heap, builtins, global_lex, property_map};
use crate::runtime::Value;
use crate::fast_hash::HashMap;
use std::cell::Cell;

#[derive(Default)]
pub(crate) struct RealmData {
    /// 0 for the realm the heap was made with.
    pub(crate) number: u32,
    /// The first of the objects its bootstrap made, which come one after another.
    pub(super) first_object: usize,
    pub(crate) global_object_id: usize,
    pub(crate) global_lex: global_lex::GlobalLex,
    /// The built-in globals (constructors and namespaces) as they were after bootstrap,
    /// by name. Engine lookups of intrinsics use this table, so a script that replaces
    /// a global does not change how literals, functions or errors behave.
    pub(crate) intrinsics: HashMap<String, usize>,
    /// `Object.prototype`, which ordinary objects inherit.
    pub(crate) object_prototype_id: Option<usize>,
    pub(crate) array_prototype_id: Option<usize>,
    pub(crate) string_prototype_id: Cell<Option<usize>>,
    pub(crate) regexp_prototype_id: Option<usize>,
    pub(crate) array_buffer_prototype_id: Option<usize>,
    pub(crate) typed_array_constructor_id: Option<usize>,
    pub(crate) typed_array_prototype_id: Option<usize>,
    /// Each element kind's prototype, in `ElementKind::ALL` order.
    pub(crate) typed_prototypes: [Option<usize>; 12],
    pub(crate) data_view_prototype_id: Option<usize>,
    /// The prototypes of the built-in iterator objects, by `IteratorKind`,
    /// and of generator objects, fixed at bootstrap so that a
    /// script replacing the `Iterator` global does not change them.
    pub(crate) iterator_prototypes: [Option<usize>; 5],
    /// What generators and async generators inherit from.
    pub(crate) generator_prototypes: [Option<usize>; 2],
    /// What generator, async generator and async functions inherit from (`BytecodeChunk::special_kind`).
    pub(crate) special_functions: [Option<usize>; 3],
    /// The object `realm/generic.js` puts its functions on.
    pub(crate) generic_builtins_id: Option<usize>,
    /// What `ShadowRealm` turns a value of another realm into one of this with.
    pub(crate) wrap_value: Option<Value>,
    /// The intrinsics `Temporal` needs.
    pub(crate) temporal: builtins::temporal::State,
    /// The keys of `arguments` objects, by twice the number of values and whether they have a callee.
    pub(crate) arguments_keys: [Option<property_map::PropertyMap>; 18],
    pub(crate) legacy_regexp: builtins::LegacyRegExp,
    /// The epochs of `constructor` and `Symbol.species` when every typed array constructor last
    /// checked out as the specification has it.
    pub(crate) species_baseline: Cell<Option<[u64; 3]>>,
    /// The epochs of the keys a RegExp method reads, when `RegExp.prototype` was last found untouched.
    pub(crate) regexp_baseline: Cell<Option<[u64; 19]>>,
    /// The epochs of the keys an `Array` method reads from the shared prototypes, when they were
    /// last found as the specification has them.
    pub(crate) array_baseline: Cell<Option<[u64; 5]>>,
}

impl RealmData {
    /// The objects the engine itself refers to.
    pub(super) fn roots(&self) -> impl Iterator<Item = usize> + '_ {
        [
            Some(self.global_object_id),
            self.object_prototype_id,
            self.array_prototype_id,
            self.generic_builtins_id,
            self.array_buffer_prototype_id,
            self.typed_array_constructor_id,
            self.typed_array_prototype_id,
            self.string_prototype_id.get(),
            self.regexp_prototype_id,
            self.data_view_prototype_id,
            self.global_lex.object,
        ]
        .into_iter()
        .chain(self.typed_prototypes)
        .chain(self.iterator_prototypes)
        .chain(self.generator_prototypes)
        .chain(self.special_functions)
        .flatten()
        .chain(self.temporal.roots())
        .chain(self.intrinsics.values().copied())
    }
}

/// Kinds of values without a slot for a prototype, as `subclass::exotic_key` numbers them, and the
/// constructor each belongs to.
const HOMES: [(u8, &str); 5] = [(0, "Array"), (1, "Map"), (2, "Set"), (3, "Date"), (4, "Promise")];

impl Heap {
    /// Whether there is more than the realm the heap was made with.
    #[inline(always)]
    pub(crate) fn has_realms(&self) -> bool {
        !self.parked.is_empty()
    }

    /// What marks a builtin's number as one of the running realm.
    #[inline(always)]
    pub(crate) fn realm_tag(&self) -> u32 {
        self.realm.number << builtins::REALM_SHIFT
    }

    /// Makes realm `number` the running one; gives the one that was.
    #[inline]
    pub(crate) fn enter_realm(&mut self, number: u32) -> u32 {
        let from = self.realm.number;
        if from == number {
            return from;
        }
        let Some(mut next) = self.parked.get_mut(number as usize).and_then(Option::take) else { return from };
        std::mem::swap(&mut self.realm, &mut *next);
        self.parked[from as usize] = Some(next);
        self.touch_all_props();
        self.chain_epoch += 1;
        from
    }

    /// The data of realm `number`, running or not.
    pub(crate) fn realm_data(&self, number: u32) -> &RealmData {
        match self.parked.get(number as usize) {
            Some(Some(parked)) => parked,
            _ => &self.realm,
        }
    }

    /// The built-in global `name` of realm `number`.
    pub(crate) fn intrinsic_of(&self, number: u32, name: &str) -> Value {
        self.realm_data(number).intrinsics.get(name).map_or(Value::Undefined, |&id| Value::Object(id))
    }

    /// The `prototype` of the built-in constructor `name` of realm `number`.
    pub(crate) fn prototype_of(&self, number: u32, name: &str) -> Option<usize> {
        self.get_prop(self.intrinsic_of(number, name).as_object_id()?, "prototype").as_object_id()
    }

    /// The realm a function belongs to. An object that is no function counts as the running realm's.
    pub(crate) fn function_realm(&self, function: &Value) -> u32 {
        if !self.has_realms() {
            return 0;
        }
        self.live_function_realm(function).unwrap_or(self.realm.number)
    }

    /// `GetFunctionRealm`: `None` for a revoked proxy.
    pub(crate) fn live_function_realm(&self, function: &Value) -> Option<u32> {
        let mut at = function.clone();
        loop {
            at = match at {
                Value::Builtin(id) | Value::BoundBuiltin(_, id, _) => return Some(id >> builtins::REALM_SHIFT),
                Value::DynamicFunction(index) => return Some(self.function_realms.get(&index).copied().unwrap_or(0)),
                Value::Function(_) => return Some(0),
                Value::BoundFunction(bound) => bound.target.clone(),
                Value::Object(id) if self.is_proxy_object(id) => match self.proxy_handler_value(id) {
                    None | Some(Value::Null) => return None,
                    Some(_) => self.proxy_target_value(id)?,
                },
                Value::Object(id) => match self.get_prop(id, "__call__") {
                    Value::Undefined => return Some(self.realm.number),
                    call => call,
                },
                _ => return Some(self.realm.number),
            };
        }
    }

    /// The intrinsic prototype of realm `to` that is what `prototype` is in realm `from`.
    pub(crate) fn counterpart(&mut self, prototype: usize, from: u32, to: u32) -> usize {
        if from == to {
            return prototype;
        }
        if self.realm_data(from).temporal.protos.contains(&Some(prototype)) {
            let back = self.enter_realm(to);
            builtins::temporal::realize(self);
            self.enter_realm(back);
        }
        let (a, b) = (self.realm_data(from), self.realm_data(to));
        let special = a.special_functions.iter().zip(&b.special_functions);
        let fixed = special.chain(a.generator_prototypes.iter().zip(&b.generator_prototypes)).chain(a.temporal.protos.iter().zip(&b.temporal.protos));
        if let Some((_, Some(found))) = fixed.into_iter().find(|(known, _)| **known == Some(prototype)) {
            return *found;
        }
        let home = |constructor: usize| self.get_prop(constructor, "prototype").as_object_id();
        for (name, &constructor) in &a.intrinsics {
            if home(constructor) == Some(prototype)
                && let Some(found) = b.intrinsics.get(name).and_then(|&other| home(other))
            {
                return found;
            }
        }
        for name in ["SharedArrayBuffer", "SuppressedError", "DisposableStack", "AsyncDisposableStack"] {
            let of = |number: u32| {
                let constructor = self.get_prop(self.realm_data(number).global_object_id, name);
                crate::vm::props::resolve_get_prop(&constructor, "prototype", None, self).as_object_id()
            };
            if of(from) == Some(prototype)
                && let Some(found) = of(to)
            {
                return found;
            }
        }
        for name in ["Collator", "DateTimeFormat", "DisplayNames", "DurationFormat", "ListFormat", "Locale", "NumberFormat", "PluralRules", "RelativeTimeFormat", "Segmenter"] {
            let of = |number| {
                let constructor = self.get_prop(self.get_prop(self.realm_data(number).global_object_id, "Intl").as_object_id()?, name);
                crate::vm::props::resolve_get_prop(&constructor, "prototype", None, self).as_object_id()
            };
            if of(from) == Some(prototype)
                && let Some(found) = of(to)
            {
                return found;
            }
        }
        prototype
    }

    /// `GetPrototypeFromConstructor` when `prototype` of `new_target` is no object: what instances
    /// of `target` inherit, from the realm of `new_target`. `None` for a revoked proxy.
    pub(crate) fn default_prototype(&mut self, target: &Value, new_target: &Value, program: Option<&crate::vm::Program>) -> Option<Option<usize>> {
        let to = self.live_function_realm(new_target)?;
        let native = match target {
            Value::Object(_) => true,
            Value::Function(index) => program.and_then(|program| program.chunks.get(*index)).is_some_and(|chunk| chunk.source_span.as_ref().is_some_and(|source| source.native)),
            Value::DynamicFunction(index) => self.dynamic_chunks.get(*index).is_some_and(|chunk| chunk.source_span.as_ref().is_some_and(|source| source.native)),
            _ => false,
        };
        if native && let Value::Object(own) = crate::vm::props::resolve_get_prop(target, "prototype", None, self) {
            let from = self.function_realm(target);
            return Some(Some(self.counterpart(own, from, to)));
        }
        Some(self.realm_data(to).object_prototype_id)
    }

    /// Notes that a function just made belongs to the running realm.
    #[inline(always)]
    pub(crate) fn note_function(&mut self, index: usize) {
        if self.has_realms() {
            match self.realm.number {
                0 => self.function_realms.remove(&index),
                number => self.function_realms.insert(index, number),
            };
        }
    }

    /// Gives a value just made without a prototype slot the running realm's prototype for its kind.
    #[inline(always)]
    pub(crate) fn note_home(&mut self, kind: u8, id: usize) {
        if self.realm.number != 0 {
            self.record_home(kind, id);
        }
    }

    /// The same for a map or set that is weak, which counts as made only then.
    pub(crate) fn note_weak(&mut self, value: &Value, weak: bool) {
        if weak
            && self.realm.number != 0
            && let Some(prototype) = self.prototype_of(self.realm.number, if matches!(value, Value::Map(_)) { "WeakMap" } else { "WeakSet" })
        {
            self.set_exotic_prototype(value, prototype);
        }
    }

    #[cold]
    fn record_home(&mut self, kind: u8, id: usize) {
        let prototype = match kind {
            0 => self.realm.array_prototype_id,
            _ => HOMES.iter().find(|home| home.0 == kind).and_then(|(_, name)| self.prototype_of(self.realm.number, name)),
        };
        if let Some(prototype) = prototype {
            self.odd_receivers |= u64::from(kind != 0);
            self.exotic_prototypes.insert((kind, id), prototype);
        }
    }

    /// Makes a realm with its own global object and intrinsics; the running one stays.
    pub(crate) fn make_realm(&mut self) -> u32 {
        if self.parked.is_empty() {
            self.parked.push(None);
        }
        let number = self.parked.len() as u32;
        let first_object = self.objects.len();
        self.parked.push(Some(Box::new(RealmData { number, first_object, ..RealmData::default() })));
        let from = self.enter_realm(number);
        let (free, released) = (std::mem::take(&mut self.free.objects), std::mem::take(&mut self.released));
        self.bootstrap();
        if self.is_html_dda_object_id.is_some() {
            self.init_test262_globals();
        }
        self.free.objects = free;
        self.released = released;
        self.tag_builtins(first_object);
        crate::realm::install_self_hosted(self);
        self.enter_realm(from);
        number
    }

    /// Marks the builtins that objects from `first` on hold as the running realm's.
    pub(crate) fn tag_builtins(&mut self, first: usize) {
        let tag = self.realm_tag();
        if tag == 0 {
            return;
        }
        let mark = |value: &mut Value| {
            if let Value::Builtin(id) | Value::BoundBuiltin(_, id, _) = value {
                *id |= tag;
            }
        };
        for object in &mut self.objects[first..] {
            object.props.values_mut().for_each(mark);
        }
        for (_, accessors) in self.js_accessors.iter_mut().filter(|(id, _)| **id >= first) {
            for (getter, setter) in accessors.values_mut() {
                mark(getter);
                mark(setter);
            }
        }
        self.touch_all_props();
    }
}
