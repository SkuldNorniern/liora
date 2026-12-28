//! `Iterator.prototype.includes(searchElement [, skippedElements])`.
use super::array::same_value_zero;
use super::temporal::cx::{self, Cx, R, Task, Throw};
use super::{BuiltinContext, BuiltinError, is_callable_value, is_truthy};
use crate::runtime::Value;

const MAX_SAFE_INTEGER: f64 = 9007199254740991.0;

pub fn includes(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    cx::drive(args, ctx, |cx, args| -> Task { Box::pin(run(cx, args)) })
}

async fn run(cx: Cx, args: Vec<Value>) -> R<Value> {
    let this = args.first().cloned().unwrap_or(Value::Undefined);
    if this.is_primitive() {
        return cx::type_error("Iterator.prototype.includes called on a non-object");
    }
    let target = args.get(1).cloned().unwrap_or(Value::Undefined);
    let to_skip = match skipped(args.get(2).unwrap_or(&Value::Undefined)) {
        Ok(count) => count,
        Err(thrown) => {
            close(&cx, &this).await;
            return Err(thrown);
        }
    };
    let next = cx.get(&this, "next").await;
    let mut seen = 0.0;
    loop {
        let result = cx.call(next.clone(), this.clone(), Vec::new()).await;
        if result.is_primitive() {
            return cx::type_error("iterator result is not an object");
        }
        if is_truthy(&cx.get(&result, "done").await) {
            return Ok(Value::Bool(false));
        }
        let value = cx.get(&result, "value").await;
        if seen < to_skip {
            seen += 1.0;
            continue;
        }
        if same_value_zero(&value, &target) {
            let method = cx.get(&this, "return").await;
            if is_callable_value(&method, cx.heap()) {
                let reply = cx.call(method, this, Vec::new()).await;
                if reply.is_primitive() {
                    return cx::type_error("iterator return result is not an object");
                }
            }
            return Ok(Value::Bool(true));
        }
    }
}

fn skipped(value: &Value) -> R<f64> {
    let number = match value {
        Value::Undefined => return Ok(0.0),
        Value::Int(n) => f64::from(*n),
        Value::Number(n) => *n,
        _ => return cx::type_error("skippedElements must be a number"),
    };
    if number.is_nan() || (number.is_finite() && number.trunc() != number) {
        return cx::type_error("skippedElements must be an integer");
    }
    if number < 0.0 || (number.is_finite() && number > MAX_SAFE_INTEGER) {
        return cx::range("skippedElements is out of range");
    }
    Ok(number)
}

async fn close(cx: &Cx, iterator: &Value) {
    let closing = async {
        let method = cx.get_r(iterator, "return").await?;
        if is_callable_value(&method, cx.heap()) {
            cx.call_r(method, iterator.clone(), Vec::new()).await?;
        }
        Ok::<(), Throw>(())
    };
    let _ = cx.guarded(closing).await;
}
