use crate::host;
use crate::runtime::{Heap, Value};
use std::io::Write;

pub fn print(args: &[Value], _heap: &mut Heap) -> Value {
    let strings: Vec<String> = args.iter().map(|v| v.to_string()).collect();
    let refs: Vec<&str> = strings.iter().map(|s| s.as_str()).collect();
    if !host::print_via_host(&refs) {
        let mut out = std::io::stdout();
        for (i, s) in refs.iter().enumerate() {
            if i > 0 {
                let _ = write!(out, " ");
            }
            let _ = write!(out, "{}", s);
        }
        let _ = writeln!(out);
        let _ = out.flush();
    }
    Value::Undefined
}

/// Internal dispatch receives the callable separately from its JS receiver.
pub fn call(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    let binding = match args.first() {
        Some(Value::Object(id)) => ctx.heap.host_function_binding(*id),
        _ => None,
    }.ok_or_else(|| super::BuiltinError::Throw(Value::String("TypeError: invalid host function".into())))?;
    let this = args.get(1).unwrap_or(&Value::Undefined);
    let step = host::call_converting(binding, this.clone(), args.get(2..).unwrap_or_default().to_vec(), ctx.heap);
    super::native_call::run(step, ctx.heap)
}
