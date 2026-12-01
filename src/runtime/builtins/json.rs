use super::native_call::{self, NativeStep};
use super::{BuiltinContext, BuiltinError, error, is_callable_value};
use crate::runtime::{Heap, Value};

pub fn parse(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let s = match args.first() {
        Some(Value::String(s)) => s.clone(),
        _ => {
            return Err(BuiltinError::Throw(Value::String(
                "JSON.parse requires a string".to_string(),
            )));
        }
    };
    let value = match crate::runtime::json_parse(&s, ctx.heap) {
        Ok(v) => v,
        Err(e) => return Err(BuiltinError::Throw(Value::String(e.message))),
    };
    let reviver = args.get(1).cloned().unwrap_or(Value::Undefined);
    if !is_callable_value(&reviver, ctx.heap) {
        return Ok(value);
    }
    let root_id = ctx.heap.alloc_object();
    let root = Value::Object(root_id);
    ctx.heap.set_prop(root_id, "", value);
    let stack = vec![Walk::Visit {
        holder: root.clone(),
        key: String::new(),
    }];
    native_call::run(walk_step(stack, reviver, root, ctx.heap), ctx.heap)
}

/// One pending item of the reviver walk (InternalizeJSONProperty).
enum Walk {
    /// Queue `holder[key]` for revival; its children are visited first.
    Visit { holder: Value, key: String },
    /// Call the reviver on `holder[key]` after its children were revived.
    Revive { holder: Value, key: String },
}

/// Runs the walk until the reviver must be called, then parks the rest of
/// the walk in the continuation.
fn walk_step(mut stack: Vec<Walk>, reviver: Value, root: Value, heap: &mut Heap) -> NativeStep {
    while let Some(item) = stack.pop() {
        match item {
            Walk::Visit { holder, key } => {
                let value = holder_get(heap, &holder, &key);
                let children = match &value {
                    Value::Object(id) => super::object::visible_object_property_names(heap, *id),
                    Value::Array(id) => (0..heap.array_len(*id)).map(|i| i.to_string()).collect(),
                    _ => Vec::new(),
                };
                let is_container = matches!(value, Value::Object(_) | Value::Array(_));
                stack.push(Walk::Revive {
                    holder: holder.clone(),
                    key: key.clone(),
                });
                if is_container {
                    for child in children.into_iter().rev() {
                        stack.push(Walk::Visit {
                            holder: value.clone(),
                            key: child,
                        });
                    }
                }
            }
            Walk::Revive { holder, key } => {
                let value = holder_get(heap, &holder, &key);
                let callee = reviver.clone();
                let this_arg = holder.clone();
                let args = vec![Value::String(key.clone()), value];
                return NativeStep::Call {
                    callee,
                    this_arg,
                    args,
                    then: Box::new(move |result, heap| {
                        if matches!(result, Value::Undefined) {
                            holder_delete(heap, &holder, &key);
                        } else {
                            holder_set(heap, &holder, &key, result);
                        }
                        walk_step(stack, reviver, root, heap)
                    }),
                };
            }
        }
    }
    NativeStep::Done(holder_get(heap, &root, ""))
}

fn holder_get(heap: &Heap, holder: &Value, key: &str) -> Value {
    match holder {
        Value::Object(id) => heap.get_prop(*id, key),
        Value::Array(id) => heap.get_array_prop(*id, key),
        _ => Value::Undefined,
    }
}

fn holder_set(heap: &mut Heap, holder: &Value, key: &str, value: Value) {
    match holder {
        Value::Object(id) => heap.set_prop(*id, key, value),
        Value::Array(id) => heap.set_array_prop(*id, key, value),
        _ => {}
    }
}

fn holder_delete(heap: &mut Heap, holder: &Value, key: &str) {
    match holder {
        Value::Object(id) => {
            heap.delete_prop(*id, key);
        }
        Value::Array(id) => heap.delete_array_prop(*id, key),
        _ => {}
    }
}

pub fn stringify(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let arg = args.first().unwrap_or(&Value::Undefined);
    match crate::runtime::json_stringify(arg, ctx.heap) {
        Ok(Some(s)) => Ok(Value::String(s)),
        Ok(None) => Ok(Value::Undefined),
        Err(e) if e.circular => Err(BuiltinError::Throw(error::type_error(
            &[Value::String(
                "Converting circular structure to JSON".to_string(),
            )],
            ctx.heap,
        ))),
        Err(_) => Ok(Value::Undefined),
    }
}

#[cfg(test)]
mod tests {
    use crate::driver::Driver;

    #[test]
    fn json_parse_reviver_walks_bottom_up() {
        let r = Driver::run(
            "function main() {
  var s = 0;
  var r = JSON.parse('{\"a\":{\"$date\":5}}', function(k, v) { return v && typeof v === 'object' && '$date' in v ? 'REV' : v; });
  if (r.a === 'REV') s += 1;
  var d = JSON.parse('{\"x\":1,\"y\":2}', function(k, v) { return k === 'x' ? undefined : v; });
  if (!('x' in d) && d.y === 2) s += 2;
  var h = JSON.parse('{\"a\":1}', function(k, v) { return k === 'a' ? this.a + 10 : v; });
  if (h.a === 11) s += 4;
  var arr = JSON.parse('[1,2,3]', function(k, v) { return typeof v === 'number' ? v * 2 : v; });
  if (arr.join(',') === '2,4,6') s += 8;
  var order = [];
  JSON.parse('{\"a\":[1,{\"b\":2}]}', function(k, v) { order.push(k); return v; });
  if (order.join('|') === '0|b|1|a|') s += 16;
  return s;
}",
        );
        assert_eq!(r.ok(), Some(31));
    }
}
