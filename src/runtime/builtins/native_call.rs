//! Builtins that call back into script (`sort` with a comparator,
//! `replace` with a function, `map` on a callback, ...) without re-entering
//! the interpreter. A builtin answers with [`NativeStep::Call`]: the VM calls
//! the function like any other call and hands its result to the `then`
//! continuation, which may ask for another call or finish.

use std::rc::Rc;

use super::BuiltinError;
use crate::runtime::{Heap, Value};

/// What a native continuation wants next.
pub enum NativeStep {
    /// The builtin's result.
    Done(Value),
    /// Throw this value from the builtin.
    Throw(Value),
    /// Call `callee` and continue with its result.
    Call {
        callee: Value,
        this_arg: Value,
        args: Vec<Value>,
        then: NativeThen,
    },
}

pub type NativeThen = Box<dyn FnOnce(Value, &mut Heap) -> NativeStep>;

/// A continuation waiting on the heap for the VM to pick it up.
pub struct Parked(pub NativeThen);

impl std::fmt::Debug for Parked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Parked")
    }
}

impl std::fmt::Debug for NativeStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Done(value) => f.debug_tuple("Done").field(value).finish(),
            Self::Throw(value) => f.debug_tuple("Throw").field(value).finish(),
            Self::Call { callee, .. } => f.debug_struct("Call").field("callee", callee).finish_non_exhaustive(),
        }
    }
}

/// Turns a step into what a throwing builtin returns. A call is handed to
/// the VM as an invocation, with its continuation parked on the heap.
pub fn run(step: NativeStep, heap: &mut Heap) -> Result<Value, BuiltinError> {
    match step {
        NativeStep::Done(value) => Ok(value),
        NativeStep::Throw(value) => Err(BuiltinError::Throw(value)),
        NativeStep::Call { callee, this_arg, args, then } => {
            heap.park_native_then(then);
            Err(BuiltinError::Invoke { callee, this_arg, args, new_object: None })
        }
    }
}

/// Calls `callee` once per index in `0..count`, in order. `args` builds each
/// call's arguments; `step` sees each result and returns false to stop early;
/// `finish` turns the state into the builtin's result.
pub struct Each<S> {
    pub callee: Value,
    pub this_arg: Value,
    pub count: usize,
    pub args: Rc<dyn Fn(&mut Heap, &S, usize) -> Vec<Value>>,
    pub step: Rc<dyn Fn(&mut Heap, &mut S, usize, Value) -> bool>,
    pub finish: Rc<dyn Fn(&mut Heap, S) -> Value>,
}

impl<S: 'static> Each<S> {
    pub fn start(self, state: S, heap: &mut Heap) -> NativeStep {
        Rc::new(self).at(state, 0, heap)
    }

    fn at(self: Rc<Self>, state: S, index: usize, heap: &mut Heap) -> NativeStep {
        if index >= self.count {
            return NativeStep::Done((self.finish)(heap, state));
        }
        let args = (self.args)(heap, &state, index);
        let (callee, this_arg) = (self.callee.clone(), self.this_arg.clone());
        NativeStep::Call {
            callee,
            this_arg,
            args,
            then: Box::new(move |result, heap| {
                let mut state = state;
                if (self.step)(heap, &mut state, index, result) {
                    self.at(state, index + 1, heap)
                } else {
                    NativeStep::Done((self.finish)(heap, state))
                }
            }),
        }
    }
}

/// `ToPropertyKey`: primitives convert directly; an object goes through its
/// `toString` (then `valueOf`), which may be script and may throw.
pub fn to_property_key(value: Value, heap: &mut Heap, then: Box<dyn FnOnce(String, &mut Heap) -> NativeStep>) -> NativeStep {
    let Value::Object(id) = value else {
        return then(super::to_prop_key_with_heap(&value, heap), heap);
    };
    to_primitive_string(id, ["toString", "valueOf"], heap, then)
}

fn to_primitive_string(
    id: usize,
    order: [&'static str; 2],
    heap: &mut Heap,
    then: Box<dyn FnOnce(String, &mut Heap) -> NativeStep>,
) -> NativeStep {
    for (position, name) in order.iter().enumerate() {
        let method = heap.get_prop(id, name);
        if !super::is_callable_value(&method, heap) {
            continue;
        }
        let rest = order[position + 1..].to_vec();
        return NativeStep::Call {
            callee: method,
            this_arg: Value::Object(id),
            args: Vec::new(),
            then: Box::new(move |result, heap| match result {
                Value::Object(_) | Value::Array(_) => match rest.first() {
                    Some(next) => to_primitive_string(id, [next, next], heap, then),
                    None => NativeStep::Throw(super::error::type_error(
                        &[Value::String("Cannot convert object to primitive value".to_string())],
                        heap,
                    )),
                },
                primitive => then(super::to_prop_key_with_heap(&primitive, heap), heap),
            }),
        };
    }
    NativeStep::Throw(super::error::type_error(&[Value::String("Cannot convert object to primitive value".to_string())], heap))
}
