//! Where compiled code finds an object's properties in memory, and what it remembers of a read.

use super::HeapObject;
use super::property_map::MapLayout;
use crate::runtime::{Heap, JsStr, Value};
use std::sync::LazyLock;

static PROTOTYPE_BUCKET: LazyLock<usize> = LazyLock::new(|| super::prop_epoch_bucket(super::prop_key_hash("prototype")));

/// Byte offsets, all but `size` and `table_id` from an object's start.
pub(crate) struct ObjectLayout {
    pub size: usize,
    /// Which kind of keys the object has.
    pub keys: usize,
    /// Of shared keys, the pointer to their table.
    pub table: usize,
    /// The id in what that points to.
    pub table_id: usize,
    pub values: usize,
    pub count: usize,
    pub prototype: usize,
}

/// `ObjectLayout::keys` of an object without keys.
pub(crate) use super::property_map::NO_KEYS;

pub(crate) fn object_layout() -> &'static ObjectLayout {
    static LAYOUT: std::sync::OnceLock<ObjectLayout> = std::sync::OnceLock::new();
    LAYOUT.get_or_init(|| {
        let (map, props) = (MapLayout::probe(), std::mem::offset_of!(HeapObject, props));
        ObjectLayout {
            size: size_of::<HeapObject>(),
            keys: props + map.keys,
            table: props + map.table,
            table_id: map.table_id,
            values: props + map.values,
            count: props + map.count,
            prototype: std::mem::offset_of!(HeapObject, prototype),
        }
    })
}

/// What one place in compiled code remembers of a global: `holder` and `at` are bytes into the
/// objects and into its values. It holds while `chain_epoch` stays.
#[derive(Default)]
#[repr(C)]
pub(crate) struct GlobalSite {
    pub keys: u64,
    pub epoch: u64,
    pub holder: usize,
    pub at: usize,
}

/// The typed array one place in compiled code saw last: `views` is the heap's `view_epoch` then.
#[derive(Default)]
#[repr(C)]
pub(crate) struct ElementSite {
    pub views: u64,
    pub id: usize,
    pub data: usize,
    pub length: usize,
    pub kind: i64,
    /// `chain_epoch`, when `length` is what the built-in getter gives.
    pub chain: u64,
}

/// The private field one place in compiled code used last: its key, and where objects with `keys` have it.
#[derive(Default)]
pub(crate) struct PrivateSite {
    name: Option<JsStr>,
    keys: u64,
    at: usize,
}

/// The `prototype` of the closure one `new` called last.
#[derive(Default)]
pub(crate) struct NewSite {
    /// One more than the closure's number.
    closure: usize,
    prototype: usize,
    epoch: u64,
    collections: u64,
}

/// The class whose method did `super` last at one place, and what it looked in.
#[derive(Default)]
pub(crate) struct SuperSite {
    class: Option<usize>,
    epochs: (u64, u64),
    base: usize,
}

/// Of a vector of vectors: an entry's size, and where in it the address and the count are.
pub(crate) struct ListLayout {
    pub size: usize,
    pub address: usize,
    pub count: usize,
}

pub(crate) fn list_layout() -> &'static ListLayout {
    static LAYOUT: std::sync::OnceLock<ListLayout> = std::sync::OnceLock::new();
    LAYOUT.get_or_init(|| {
        let (address, count) = super::property_map::vec_words::<Value>();
        ListLayout { size: size_of::<Vec<Value>>(), address: address * 8, count: count * 8 }
    })
}

/// Where the heap has its maps and its sets, and of one its size and whether it is weak.
pub(crate) struct TableLayout {
    pub maps: usize,
    pub sets: usize,
    pub size: usize,
    pub weak: usize,
}

pub(crate) fn table_layout() -> &'static TableLayout {
    static LAYOUT: std::sync::OnceLock<TableLayout> = std::sync::OnceLock::new();
    LAYOUT.get_or_init(|| {
        use super::collections::Table;
        let pointer = super::property_map::vec_words::<Table>().0 * 8;
        TableLayout {
            maps: std::mem::offset_of!(Heap, maps) + pointer,
            sets: std::mem::offset_of!(Heap, sets) + pointer,
            size: size_of::<Table>(),
            weak: std::mem::offset_of!(Table, weak),
        }
    })
}

/// Where the heap has the code of its functions and the cells they captured, in bytes.
pub(crate) struct FunctionLayout {
    pub chunks: usize,
    pub captures: usize,
}

pub(crate) fn function_layout() -> &'static FunctionLayout {
    static LAYOUT: std::sync::OnceLock<FunctionLayout> = std::sync::OnceLock::new();
    LAYOUT.get_or_init(|| {
        let chunks = super::property_map::vec_words::<std::rc::Rc<crate::ir::bytecode::BytecodeChunk>>().0;
        let captures = super::property_map::vec_words::<super::captures::Captures>().0;
        FunctionLayout {
            chunks: std::mem::offset_of!(Heap, dynamic_chunks) + chunks * 8,
            captures: std::mem::offset_of!(Heap, dynamic_captures) + captures * 8,
        }
    })
}

/// The function one place in compiled code called last, when its code can be entered directly.
#[repr(C)]
pub(crate) struct CallSite {
    /// What the heap's list of code has for it.
    pub chunk: usize,
    /// The number of a function of `program`, or one no function has.
    pub function: usize,
    pub program: usize,
    /// Where the entry of its newest code is.
    pub door: usize,
    /// Nothing else gets the address `chunk` while this is here.
    pub known: std::rc::Weak<crate::ir::bytecode::BytecodeChunk>,
}

impl Default for CallSite {
    fn default() -> Self {
        Self { chunk: 0, function: usize::MAX, program: 0, door: 0, known: std::rc::Weak::new() }
    }
}

impl Heap {
    /// The place of the private field `name` of `object`, by what the site remembers.
    #[inline(always)]
    pub(crate) fn private_field(&mut self, object: &Value, name: &Value, site: &mut PrivateSite) -> Option<&mut Value> {
        let (Value::Object(id), Value::String(name)) = (object, name) else { return None };
        let props = &mut self.objects.get_mut(*id)?.props;
        if props.keys_id() != site.keys || !site.name.as_ref().is_some_and(|known| JsStr::ptr_eq(known, name)) {
            if !props.is_shared() || !name.ends_with('f') {
                return None;
            }
            let (at, _) = props.find(name)?;
            *site = PrivateSite { name: Some(name.clone()), keys: props.keys_id(), at };
        }
        props.at_mut(site.at)
    }

    /// The place that holds the address of the first array.
    pub(crate) fn arrays_place(&self) -> *const *const u8 {
        let pointer = super::property_map::vec_words::<Vec<Value>>().0;
        (&raw const self.arrays).cast::<*const u8>().wrapping_add(pointer)
    }

    /// Has `site` remember typed array `value`, for writing its elements or for reading them.
    pub(crate) fn note_elements(&self, value: &Value, writes: bool, site: &mut ElementSite) {
        let Value::Object(id) = *value else { return };
        let Some(view) = self.typed_view(id) else { return };
        let Some(buffer) = self.array_buffer_data(view.buffer) else { return };
        if buffer.block.is_some() || (writes && buffer.immutable) {
            return;
        }
        let Some(length) = self.typed_length_checked(view) else { return };
        let data = buffer.bytes.as_ptr() as usize + view.offset;
        *site = ElementSite { views: self.view_epoch, id, data, length, kind: view.kind as i64, chain: 0 };
    }

    /// The same for reading its `length`, when that is the built-in one.
    pub(crate) fn note_length(&self, value: &Value, site: &mut ElementSite) {
        let Value::Object(id) = *value else { return };
        if self.typed_view(id).is_none() || !self.has_builtin_typed_length(id) {
            return;
        }
        if let Some(object) = self.objects.get(id) {
            object.on_chain.set(true);
            self.note_elements(value, false, site);
            site.chain = self.chain_epoch;
        }
    }

    /// `ensure_dynamic_function_prototype`, by what the site remembers.
    #[inline(always)]
    pub(crate) fn prototype_at(&mut self, closure: usize, site: &mut NewSite) -> usize {
        let epoch = self.prop_epochs[*PROTOTYPE_BUCKET];
        if site.closure == closure + 1 && site.epoch == epoch && site.collections == self.collections {
            return site.prototype;
        }
        let prototype = self.ensure_dynamic_function_prototype(closure);
        let epoch = self.prop_epochs[*PROTOTYPE_BUCKET];
        *site = NewSite { closure: closure + 1, prototype, epoch, collections: self.collections };
        prototype
    }

    /// `super_base`, by what the site remembers.
    #[inline(always)]
    pub(crate) fn super_base_at(&mut self, class: &Value, is_static: bool, site: &mut SuperSite) -> Value {
        let Value::DynamicFunction(closure) = *class else {
            return crate::runtime::builtins::class_members::super_base(class, is_static, self);
        };
        let epochs = (self.prop_epochs[*PROTOTYPE_BUCKET], self.prop_epoch_all);
        if site.class == Some(closure) && site.epochs == epochs {
            return Value::Object(site.base);
        }
        let base = crate::runtime::builtins::class_members::super_base(class, is_static, self);
        if let Value::Object(base) = base {
            let epochs = (self.prop_epochs[*PROTOTYPE_BUCKET], self.prop_epoch_all);
            *site = SuperSite { class: Some(closure), epochs, base };
        }
        base
    }

    /// The place that holds the address of the first object.
    pub(crate) fn objects_place(&self) -> *const *const u8 {
        let pointer = super::property_map::vec_words::<HeapObject>().0;
        (&raw const self.objects).cast::<*const u8>().wrapping_add(pointer)
    }

    /// `quick_global`, by what the site remembers.
    #[inline(always)]
    pub(crate) fn global_at(&self, name: &JsStr, site: &mut GlobalSite) -> Option<Value> {
        if site.keys != 0
            && self.chain_epoch == site.epoch
            && let Some(object) = self.objects.get(site.holder / size_of::<HeapObject>())
            && object.props.keys_id() == site.keys
            && let Some(value) = object.props.at(site.at / size_of::<Value>())
        {
            return (*value != Value::Uninit).then(|| value.clone());
        }
        self.learn_global(name, site)
    }

    /// The object that global `holder` is and the builtin its property `name` is.
    pub(crate) fn steady_builtin(&self, holder: &str, name: &str) -> Option<(usize, u32)> {
        let own = |id: usize, key: &str| self.objects.get(id)?.props.get(key);
        if self.lex_object().is_some_and(|id| own(id, holder).is_some()) {
            return None;
        }
        match own(self.global_object(), holder)? {
            Value::Object(id) => match own(*id, name)? {
                Value::Builtin(builtin) => Some((*id, *builtin)),
                _ => None,
            },
            _ => None,
        }
    }

    #[cold]
    #[inline(never)]
    fn learn_global(&self, name: &JsStr, site: &mut GlobalSite) -> Option<Value> {
        let value = self.quick_global(name)?;
        let lexical = self.lex_object().filter(|id| self.objects.get(*id).is_some_and(|object| object.props.find(name).is_some()));
        let holder = lexical.unwrap_or_else(|| self.global_object());
        if let Some((keys, at)) = self.own_place(holder, name) {
            for object in self.lex_object().into_iter().chain([holder]).filter_map(|id| self.objects.get(id)) {
                object.on_chain.set(true);
            }
            *site = GlobalSite { keys, epoch: self.chain_epoch, holder: holder * size_of::<HeapObject>(), at: at * size_of::<Value>() };
        }
        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sites_forget_when_prototypes_and_kinds_change() {
        let (printed, _) = crate::realm::probe::run(
            "const out = [];
            class A { constructor(x) { this.x = x; } m() { return 'A' + this.x; } }
            const call = v => v.m(), write = (t, v) => { t.k = v; };
            let r;
            for (let i = 0; i < 900; i++) r = call(new A(i));
            A.prototype.m = function () { return 'B' + this.x; };
            const own = new A(2);
            own.m = () => 'own';
            out.push(r, call(new A(1)), call(own));
            for (let i = 0; i < 900; i++) { const q = {}; write(q, i); write(q, i + 1); r = q.k; }
            const frozen = Object.freeze({ k: 1 }), closed = Object.preventExtensions({});
            write(frozen, 5);
            write(closed, 5);
            let got = 0;
            const below = Object.create({ set k(v) { got = v; } });
            write(below, 9);
            out.push(r, frozen.k, 'k' in closed, got, Object.keys(below).length);
            function F() {}
            const make = () => new F();
            for (let i = 0; i < 900; i++) make();
            F.prototype = { z: 1 };
            out.push(make().z);
            let right = 0, count = 0;
            const fresh = n => { class T { n() { return n; } } return new T(); };
            for (; count < 900; count++) right += fresh(count).n() === count;
            out.push(right);
            return out.join();",
        );
        assert_eq!(printed, "A899,B1,own,900,1,false,9,0,1,900");
    }

    #[test]
    fn super_follows_changed_parent() {
        let (printed, _) = crate::realm::probe::run(
            "class A { m() { return 'a'; } } class B extends A { m() { return super.m(); } }
            const b = new B(), out = [];
            for (let i = 0; i < 2000; i++) {
                if (i === 1000) Object.setPrototypeOf(B.prototype, { m() { return 'c'; } });
                if (i === 999 || i === 1999) out.push(b.m());
                b.m();
            }
            return out.join();",
        );
        assert_eq!(printed, "a,c");
    }

    #[test]
    fn values_are_where_the_layout_says() {
        let mut heap = Heap::new();
        let id = heap.alloc_object();
        for (index, key) in ["a", "b", "c"].into_iter().enumerate() {
            heap.set_prop(id, key, Value::Int(index as i32));
        }
        let layout = object_layout();
        // SAFETY: the object exists and nothing changes it here.
        unsafe {
            let object = (*heap.objects_place()).add(id * layout.size);
            assert_ne!(object.add(layout.keys).cast::<u64>().read(), NO_KEYS);
            assert_eq!(object.add(layout.count).cast::<usize>().read(), 3);
            let table = object.add(layout.table).cast::<*const u8>().read();
            assert_eq!(table.add(layout.table_id).cast::<u64>().read(), heap.objects[id].props.keys_id());
            let values = object.add(layout.values).cast::<*const Value>().read();
            assert_eq!(*values.add(2), Value::Int(2));
        }
    }
}
