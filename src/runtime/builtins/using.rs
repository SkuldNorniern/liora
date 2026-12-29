//! What `using` declarations call: the functions of `disposable.js`, found by name.

use super::{BuiltinContext, BuiltinError};
use crate::runtime::{JsStr, Value};

const HELPERS: &str = "%using";

fn forward(name: &str, args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let Value::Object(helpers) = ctx.heap.intrinsic(HELPERS) else {
        return Err(BuiltinError::Throw(super::error::type_error(&[Value::String(JsStr::from("using declarations are not available".to_string()))], ctx.heap)));
    };
    let callee = ctx.heap.get_prop(helpers, name);
    Err(BuiltinError::Invoke { callee, this_arg: Value::Undefined, args: args.to_vec(), new_object: None })
}

pub fn open(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    forward("open", args, ctx)
}

pub fn add(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    forward("add", args, ctx)
}

pub fn fail(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    forward("fail", args, ctx)
}

pub fn close(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    forward("close", args, ctx)
}

pub fn close_async(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    forward("closeAsync", args, ctx)
}

pub fn install(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    if let Some(Value::Object(helpers)) = args.first() {
        ctx.heap.set_intrinsic(HELPERS, *helpers);
    }
    Ok(Value::Undefined)
}
