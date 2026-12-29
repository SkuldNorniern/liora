//! `Object.groupBy(items, callback)` and `Map.groupBy(items, callback)`: the self-hosted versions
//! in `generic.js` take the items one at a time and close the iterator when the callback throws.
use super::{BuiltinContext, BuiltinError};
use crate::runtime::Value;

fn hand_over(name: &str, args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let callee = ctx.heap.generic_builtin(name).unwrap_or(Value::Undefined);
    Err(BuiltinError::Invoke {
        callee,
        this_arg: args.first().cloned().unwrap_or(Value::Undefined),
        args: args.iter().skip(1).cloned().collect(),
        new_object: None,
    })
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
    fn group_by_keys_by_property_or_value() {
        let result = crate::driver::Driver::run(
            "function main() { var o = Object.groupBy([1, 2, 3], x => x % 2 ? 'odd' : 'even'); var m = Map.groupBy([1, 2, 3], x => x % 2); return Object.getPrototypeOf(o) === null && o.odd.length === 2 && m.get(1).length === 2 && m.get(0)[0] === 2 ? 1 : 0; }",
        )
        .expect("run");
        assert_eq!(result, 1);
    }
}
