//! `Object.groupBy(items, callback)` and `Map.groupBy(items, callback)`: the self-hosted versions
//! in `generic.js` take the items one at a time and close the iterator when the callback throws.
use super::{BuiltinContext, BuiltinError};
use crate::runtime::{Heap, Value};
use crate::vm::ops::value_to_prop_key_with_heap;

fn hand_over(name: &str, args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let callee = ctx.heap.generic_builtin(name).unwrap_or(Value::Undefined);
    Err(BuiltinError::Invoke {
        callee,
        this_arg: args.first().cloned().unwrap_or(Value::Undefined),
        args: args.iter().skip(1).cloned().collect(),
        new_object: None,
    })
}

/// `(groups, key, value)` for `generic.js`: puts `value` into the group of `key`, a primitive for
/// the object of `Object.groupBy` and any value for a Map. `true`: convert the key and call again.
pub fn add_to_group(args: &[Value], heap: &mut Heap) -> Value {
    let [groups, key, value] = args else { return Value::Undefined };
    match groups {
        Value::Map(map) => {
            let key = match key {
                Value::Number(n) if *n == 0.0 => Value::Int(0),
                other => other.clone(),
            };
            if let Value::Array(list) = heap.map_get(*map, &key) {
                heap.array_push(list, value.clone());
            } else {
                let list = Value::Array(heap.alloc_array_of(vec![value.clone()]));
                heap.map_set(*map, key, list);
            }
        }
        Value::Object(_) if super::native_call::is_object(key) => return Value::Bool(true),
        Value::Object(object) => {
            let key = value_to_prop_key_with_heap(key, heap);
            if let Value::Array(list) = heap.get_prop(*object, &key) {
                heap.array_push(list, value.clone());
            } else {
                let list = Value::Array(heap.alloc_array_of(vec![value.clone()]));
                heap.set_prop(*object, &key, list);
            }
        }
        _ => {}
    }
    Value::Bool(false)
}

pub fn object_group_by(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    hand_over("Object.groupBy", args, ctx)
}

pub fn map_group_by(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    hand_over("Map.groupBy", args, ctx)
}

#[cfg(test)]
mod tests {
    #[test]
    fn group_by_closes_the_iterator_when_the_callback_throws() {
        let result = crate::driver::Driver::run(
            "function main() { var closed = 0; var it = { [Symbol.iterator]() { return { next() { return { value: 1, done: false }; }, return() { closed++; return {}; } }; } }; try { Object.groupBy(it, () => { throw new RangeError('x'); }); } catch (e) { return closed === 1 && e instanceof RangeError ? 1 : 0; } return 0; }",
        )
        .expect("run");
        assert_eq!(result, 1);
    }

    #[test]
    fn group_by_converts_object_keys_once_in_order() {
        let result = crate::driver::Driver::run(
            "function main() { var log = ''; var o = Object.groupBy([1, 2], x => ({ toString() { log += x; return 'k'; } })); var m = Map.groupBy([1, 2], x => x === 1 ? -0 : NaN); return o.k.length === 2 && log === '12' && m.get(0)[0] === 1 && Object.is([...m.keys()][0], 0) && m.get(NaN)[0] === 2 ? 1 : 0; }",
        )
        .expect("run");
        assert_eq!(result, 1);
    }

    #[test]
    fn group_by_keys_by_property_or_value() {
        let result = crate::driver::Driver::run(
            "function main() { var o = Object.groupBy([1, 2, 3], x => x % 2 ? 'odd' : 'even'); var m = Map.groupBy([1, 2, 3], x => x % 2); return Object.getPrototypeOf(o) === null && o.odd.length === 2 && m.get(1).length === 2 && m.get(0)[0] === 2 ? 1 : 0; }",
        )
        .expect("run");
        assert_eq!(result, 1);
    }
}
