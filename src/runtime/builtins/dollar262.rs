//! test262 $262 host object stubs. Minimal implementation for harness-dependent tests.
use crate::runtime::JsStr;

use super::BuiltinContext;
use crate::runtime::Value;

/// A new realm: the caller gets its `$262`.
pub fn create_realm(_args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, super::BuiltinError> {
    let realm = ctx.heap.make_realm();
    let global = ctx.heap.realm_data(realm).global_object_id;
    Ok(ctx.heap.get_prop(global, "$262"))
}

pub fn eval_script(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, super::BuiltinError> {
    super::eval::eval_script(args, ctx)
}

pub fn gc(_args: &[Value], _ctx: &mut BuiltinContext) -> Result<Value, super::BuiltinError> {
    Ok(Value::Undefined)
}

pub fn detach_array_buffer(
    args: &[Value],
    ctx: &mut BuiltinContext,
) -> Result<Value, super::BuiltinError> {
    let heap = &mut ctx.heap;
    let buffer_arg = if args.len() >= 2 {
        args.get(1)
    } else {
        args.first()
    };
    let buffer = buffer_arg.and_then(|v| v.as_object_id());
    if let Some(id) = buffer {
        heap.detach_array_buffer(id);
    }
    Ok(Value::Undefined)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Heap;

    #[test]
    fn gc_is_noop() {
        let mut heap = Heap::new();
        let mut ctx = BuiltinContext { heap: &mut heap, program: None };
        let args = [];
        let result = gc(&args, &mut ctx);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), Value::Undefined);
    }

    #[test]
    fn eval_script_delegates_to_eval() {
        let mut heap = Heap::new();
        let mut ctx = BuiltinContext { heap: &mut heap, program: None };
        let args = [Value::String(JsStr::from("1 + 2".to_string()))];
        let result = eval_script(&args, &mut ctx);
        assert!(result.is_ok());
        let v = result.unwrap();
        assert_eq!(v, Value::Int(3));
    }
}
