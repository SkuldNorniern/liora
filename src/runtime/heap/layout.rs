//! Where compiled code finds an object's properties in memory, and what it remembers of a read.

use super::HeapObject;
use super::property_map::MapLayout;
use crate::runtime::{Heap, JsStr, Value};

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
}

/// `ObjectLayout::keys` of an object with shared keys.
pub(crate) use super::property_map::SHARED_KEYS;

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
        }
    })
}

/// What one place in compiled code remembers of its last read: objects with the shared keys `keys`
/// have the property `at` bytes into their values.
#[repr(C)]
#[derive(Default)]
pub(crate) struct Site {
    pub keys: u64,
    pub at: u64,
}

/// The same for a global: `at` is a position in the object `holder`.
#[derive(Default)]
pub(crate) struct GlobalSite {
    keys: u64,
    at: usize,
    holder: usize,
    /// The keys of the lexical record when it did not have the name.
    absent: Option<(u64, usize)>,
}

impl Heap {
    /// The place that holds the address of the first object.
    pub(crate) fn objects_place(&self) -> *const *const u8 {
        let pointer = super::property_map::vec_words::<HeapObject>().0;
        (&raw const self.objects).cast::<*const u8>().wrapping_add(pointer)
    }

    fn lexical_keys(&self) -> Option<(u64, usize)> {
        let object = self.objects.get(self.lex_object()?)?;
        Some((object.props.keys_id(), object.props.len()))
    }

    /// `quick_global`, by what the site remembers.
    #[inline(always)]
    pub(crate) fn global_at(&self, name: &JsStr, site: &mut GlobalSite) -> Option<Value> {
        if site.keys != 0
            && let Some(object) = self.objects.get(site.holder)
            && object.props.keys_id() == site.keys
            && (self.lex_object() == Some(site.holder) || self.lexical_keys() == site.absent)
            && let Some(value) = object.props.at(site.at)
        {
            return (*value != Value::Uninit).then(|| value.clone());
        }
        self.learn_global(name, site)
    }

    #[cold]
    #[inline(never)]
    fn learn_global(&self, name: &JsStr, site: &mut GlobalSite) -> Option<Value> {
        let value = self.quick_global(name)?;
        let lexical = self.lex_object().filter(|id| self.objects.get(*id).is_some_and(|object| object.props.find(name).is_some()));
        let holder = lexical.unwrap_or_else(|| self.global_object());
        if let Some((keys, at)) = self.own_place(holder, name) {
            *site = GlobalSite { keys, at, holder, absent: self.lexical_keys() };
        }
        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            assert_eq!(object.add(layout.keys).cast::<u64>().read(), SHARED_KEYS);
            assert_eq!(object.add(layout.count).cast::<usize>().read(), 3);
            let table = object.add(layout.table).cast::<*const u8>().read();
            assert_eq!(table.add(layout.table_id).cast::<u64>().read(), heap.objects[id].props.keys_id());
            let values = object.add(layout.values).cast::<*const Value>().read();
            assert_eq!(*values.add(2), Value::Int(2));
        }
    }
}
