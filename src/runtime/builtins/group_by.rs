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
