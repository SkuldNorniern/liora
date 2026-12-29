//! The link between the parameters of a sloppy function and its `arguments` object. A write to
//! either side reaches the other at once; a parameter read in a function that lets `arguments`
//! out asks the object first (`mapped_get`), which is where a `defineProperty`, a `delete` or a
//! `freeze` made through the escaped object is noticed. The indexes that no longer link are bits
//! of the marker property's value.

use super::internal::ARGUMENTS_OBJECT_MARKER;
use crate::runtime::heap::property_map::attr;
use crate::runtime::{Heap, Value};

const LIMIT: i32 = 30;

fn unmapped(heap: &Heap, object: usize) -> i32 {
    match heap.get_prop(object, ARGUMENTS_OBJECT_MARKER) {
        Value::Int(mask) => mask,
        _ => 0,
    }
}

fn unmap(heap: &mut Heap, object: usize, index: i32) {
    let mask = unmapped(heap, object) | 1 << index;
    heap.set_prop(object, ARGUMENTS_OBJECT_MARKER, Value::Int(mask));
}

/// Whether parameter `index` and the property of that name still stand for one variable.
pub fn is_mapped(heap: &mut Heap, object: usize, index: usize) -> bool {
    let Ok(index) = i32::try_from(index) else { return false };
    if index >= LIMIT || unmapped(heap, object) >> index & 1 == 1 {
        return false;
    }
    let key = index.to_string();
    let live = heap.own_js_accessor(object, &key).is_none() && heap.own_property_attrs(object, &key).is_some_and(|attrs| attrs & attr::WRITABLE != 0);
    if !live {
        unmap(heap, object, index);
    }
    live
}

/// A property of `object` is deleted: when it is an `arguments` object, that index stops linking.
pub fn note_delete(heap: &mut Heap, object: usize, key: &str) {
    if let Ok(index) = key.parse::<i32>()
        && index < LIMIT
        && heap.object_has_own_property(object, ARGUMENTS_OBJECT_MARKER)
    {
        unmap(heap, object, index);
    }
}

/// `(arguments, index, parameter)`: what the parameter holds now.
pub fn mapped_get(args: &[Value], heap: &mut Heap) -> Value {
    let local = args.get(2).cloned().unwrap_or(Value::Undefined);
    let (Some(Value::Object(object)), Some(Value::Int(index))) = (args.first(), args.get(1)) else { return local };
    let (object, index) = (*object, *index);
    if index >= LIMIT || unmapped(heap, object) >> index & 1 == 1 {
        return local;
    }
    let key = index.to_string();
    let Some(attrs) = heap.own_property_attrs(object, &key) else {
        unmap(heap, object, index);
        return local;
    };
    if heap.own_js_accessor(object, &key).is_some() {
        unmap(heap, object, index);
        return local;
    }
    if attrs & attr::WRITABLE == 0 {
        unmap(heap, object, index);
    }
    heap.get_prop(object, &key)
}

/// Whether the function body may hand its `arguments` to code that changes the object's properties:
/// every mention of it other than `arguments.length` and `arguments[...]` counts.
pub fn escapes(body: &str) -> bool {
    if body.contains("eval") {
        return true;
    }
    let mut rest = body;
    let mut before = 0;
    while let Some(at) = rest.find("arguments") {
        let start = before + at;
        let end = start + "arguments".len();
        let preceded = body[..start].trim_end();
        let inside_word = body[..start].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$') || body[end..].chars().next().is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$');
        if !inside_word {
            let after = body[end..].trim_start();
            let plain_member = after.starts_with(".length") && !after[".length".len()..].trim_start().starts_with('=');
            let element = after.starts_with('[');
            if preceded.ends_with("delete") || !(plain_member || element) || (element && closes_into_call(after)) {
                return true;
            }
        }
        before = end;
        rest = &body[end..];
    }
    false
}

/// `[...]` followed by `(`: the element is called with the object as `this`.
fn closes_into_call(after: &str) -> bool {
    let mut depth = 0;
    for (at, c) in after.char_indices() {
        match c {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return after[at + 1..].trim_start().starts_with('(');
                }
            }
            _ => {}
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_of_length_and_elements_do_not_let_the_object_out() {
        assert!(!escapes("{ return arguments.length + arguments[0]; }"));
        assert!(!escapes("{ arguments[0] = 1; }"));
    }

    #[test]
    fn other_uses_do_let_it_out() {
        assert!(escapes("{ return arguments; }"));
        assert!(escapes("{ f(arguments); }"));
        assert!(escapes("{ delete arguments[0]; }"));
        assert!(escapes("{ arguments.length = 0; }"));
        assert!(escapes("{ arguments[0](); }"));
        assert!(escapes("{ eval('1'); }"));
        assert!(!escapes("{ var myarguments = 1; }"));
    }
}
