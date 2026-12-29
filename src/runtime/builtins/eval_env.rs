//! The object that holds the variables a sloppy function's direct evals declare.

use crate::runtime::{Heap, Value};

/// A new variable object: it has no prototype, so only declared names are found on it.
pub fn new_env(_args: &[Value], heap: &mut Heap) -> Value {
    Value::Object(heap.alloc_object_with_prototype(None))
}
