use crate::runtime::Heap;

pub const INTERNAL_PROPERTY_PREFIX: &str = "__liora_";
pub const ARGUMENTS_OBJECT_MARKER: &str = "__liora_arguments_object__";
pub const ARGUMENTS_LENGTH_PROPERTY: &str = "length";
pub const ARGUMENTS_CALLEE_PROPERTY: &str = "callee";
pub const PROXY_OBJECT_MARKER: &str = "__liora_proxy_object__";
pub const PROXY_TARGET_VALUE: &str = "__liora_proxy_target__";
pub const PROXY_CONSTRUCTOR_MARKER: &str = "__liora_proxy_constructor__";
pub const PROXY_HANDLER_VALUE: &str = "__liora_proxy_handler__";

pub fn is_internal_property_name(name: &str) -> bool {
    name.starts_with(INTERNAL_PROPERTY_PREFIX)
}

/// Engine-owned keys that start with `__` (hidden slots and helper methods).
/// Any other `__`-prefixed key is an ordinary user property.
const INTERNAL_DOUBLE_UNDERSCORE_NAMES: &[&str] = &[
    "__call__",
    "__super__",
    "__proto__",
    "__test__",
    "__init__",
    "__push",
    "__join",
    "__isArray",
    "__defineProperty",
    "__getOwnPropertyDescriptor",
    "__getOwnPropertyNames",
    "__hasOwnProperty",
    "__propertyIsEnumerable",
    "__dirname",
    "__filename",
];
const INTERNAL_DOUBLE_UNDERSCORE_PREFIXES: &[&str] = &[
    "__liora_",
    "__ih_",
    "__iter_wrapped_",
    "__legacy_regexp_",
    "__regexp_",
    "__catch_param_",
    "__wrap_for_",
];

/// Whether a string key is engine-internal and hidden from reflection.
pub fn is_internal_key(name: &str) -> bool {
    name.starts_with("__")
        && (INTERNAL_DOUBLE_UNDERSCORE_NAMES.contains(&name)
            || INTERNAL_DOUBLE_UNDERSCORE_PREFIXES.iter().any(|prefix| name.starts_with(prefix)))
}

pub fn is_arguments_object(heap: &Heap, object_id: usize) -> bool {
    heap.object_has_own_property(object_id, ARGUMENTS_OBJECT_MARKER)
}

pub fn is_arguments_non_enumerable_property(name: &str) -> bool {
    name == ARGUMENTS_LENGTH_PROPERTY || name == ARGUMENTS_CALLEE_PROPERTY
}

pub fn should_hide_from_object_keys(heap: &Heap, object_id: usize, key: &str) -> bool {
    is_internal_property_name(key) || is_symbol_property_key(key)
        || (is_arguments_object(heap, object_id) && is_arguments_non_enumerable_property(key))
}

pub fn is_proxy_object(heap: &Heap, object_id: usize) -> bool {
    heap.object_has_own_property(object_id, PROXY_OBJECT_MARKER)
}

/// Keys of symbols made by `Symbol()` (see `Heap::symbol_property_key`): they
/// are properties but never appear among a string-keyed listing.
pub fn is_symbol_property_key(name: &str) -> bool {
    name.starts_with('\u{1}')
}
