use crate::runtime::JsStr;
use super::{BuiltinContext, BuiltinError, error};
use crate::runtime::Value;
use crate::runtime::bigint::BigInt;

fn value_arg(args: &[Value]) -> Value {
    if args.len() >= 2 {
        args[1].clone()
    } else {
        args.first().cloned().unwrap_or(Value::Undefined)
    }
}

fn throw_error(ctx: &mut BuiltinContext, kind: &str, message: &str) -> BuiltinError {
    let args = [Value::String(JsStr::from(message.to_string()))];
    let value = match kind {
        "RangeError" => error::range_error(&args, ctx.heap),
        "SyntaxError" => error::syntax_error(&args, ctx.heap),
        _ => error::type_error(&args, ctx.heap),
    };
    BuiltinError::Throw(value)
}

/// StringToBigInt: optional whitespace, then decimal with a sign, or an unsigned
/// 0x / 0o / 0b literal. Empty text is 0.
pub(crate) fn parse_bigint_text(text: &str) -> Option<BigInt> {
    let t = text.trim_matches(crate::runtime::regex::is_space);
    if t.is_empty() {
        return Some(BigInt::zero());
    }
    let lower = t.to_ascii_lowercase();
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if let Some(digits) = lower.strip_prefix(prefix) {
            if digits.starts_with(['+', '-']) {
                return None;
            }
            return BigInt::parse_radix(digits, radix);
        }
    }
    BigInt::parse_radix(t, 10)
}

fn bigint_of_primitive(value: Value, heap: &mut crate::runtime::Heap) -> Result<Value, Value> {
    let fail = |heap: &mut crate::runtime::Heap, kind: &str, message: &str| {
        let args = [Value::String(JsStr::from(message.to_string()))];
        Err(match kind {
            "RangeError" => error::range_error(&args, heap),
            "SyntaxError" => error::syntax_error(&args, heap),
            _ => error::type_error(&args, heap),
        })
    };
    match value {
        Value::BigInt(text) => Ok(Value::BigInt(text)),
        Value::Int(number) => Ok(Value::BigInt(number.to_string().into())),
        Value::Bool(flag) => Ok(Value::BigInt(if flag { "1" } else { "0" }.into())),
        Value::Number(number) => match BigInt::from_f64(number) {
            Some(big) => Ok(Value::BigInt(big.to_decimal().into())),
            None => fail(heap, "RangeError", "cannot convert non-integer Number to BigInt"),
        },
        Value::String(text) => match parse_bigint_text(&text) {
            Some(big) => Ok(Value::BigInt(big.to_decimal().into())),
            None => fail(heap, "SyntaxError", "cannot convert string to BigInt"),
        },
        Value::Undefined | Value::Null => fail(heap, "TypeError", "cannot convert undefined or null to BigInt"),
        _ => fail(heap, "TypeError", "cannot convert value to BigInt"),
    }
}

pub fn bigint_constructor(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let value = value_arg(args);
    if !super::native_call::is_object(&value) {
        return bigint_of_primitive(value, ctx.heap).map_err(BuiltinError::Throw);
    }
    let step = super::native_call::to_primitive(
        value,
        super::native_call::Hint::Number,
        ctx.heap,
        Box::new(|primitive, heap| match bigint_of_primitive(primitive, heap) {
            Ok(value) => super::native_call::NativeStep::Done(value),
            Err(thrown) => super::native_call::NativeStep::Throw(thrown),
        }),
    );
    super::native_call::run(step, ctx.heap)
}

fn bigint_arg(args: &[Value], index: usize, ctx: &mut BuiltinContext, method: &str) -> Result<BigInt, BuiltinError> {
    let wrapped = match args.get(index) {
        Some(Value::Object(id)) if index == 0 => ctx.heap.wrapped_primitive(*id),
        _ => None,
    };
    match wrapped.as_ref().or(args.get(index)) {
        Some(Value::BigInt(text)) => Ok(parse_bigint_text(text).unwrap_or_else(BigInt::zero)),
        _ => Err(throw_error(ctx, "TypeError", &format!("BigInt.{method}: argument is not a BigInt"))),
    }
}

pub fn to_bigint_primitive(value: Value, heap: &mut crate::runtime::Heap) -> Result<Value, Value> {
    match value {
        Value::Number(_) | Value::Int(_) => {
            Err(error::type_error(&[Value::String(JsStr::from("cannot convert Number to BigInt".to_string()))], heap))
        }
        other => bigint_of_primitive(other, heap),
    }
}

fn bits_arg(args: &[Value]) -> u64 {
    match args.first() {
        Some(Value::Number(n)) => *n as u64,
        Some(Value::Int(n)) => *n as u64,
        _ => 0,
    }
}

pub fn bigint_as_int_n(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let bits = bits_arg(args);
    let x = bigint_arg(args, 1, ctx, "asIntN")?;
    Ok(Value::BigInt(x.as_int_n(bits).to_decimal().into()))
}

pub fn bigint_as_uint_n(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let bits = bits_arg(args);
    let x = bigint_arg(args, 1, ctx, "asUintN")?;
    Ok(Value::BigInt(x.as_uint_n(bits).to_decimal().into()))
}

/// `BigInt.prototype.toString([radix])`; `this` is args[0].
pub fn bigint_to_string(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    super::native_call::with_primitive_at(args, 1, super::native_call::Hint::Number, bigint_to_string_primitive, ctx)
}

fn bigint_to_string_primitive(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let x = bigint_arg(args, 0, ctx, "prototype.toString")?;
    let radix = match args.get(1) {
        None | Some(Value::Undefined) => 10.0,
        Some(Value::Symbol(_) | Value::BigInt(_)) => {
            return Err(throw_error(ctx, "TypeError", "cannot convert Symbol or BigInt to a number"));
        }
        Some(v) => crate::runtime::builtins::to_number(v).trunc(),
    };
    if !(2.0..=36.0).contains(&radix) {
        return Err(throw_error(ctx, "RangeError", "toString() radix must be between 2 and 36"));
    }
    Ok(Value::String(JsStr::from(x.to_radix(radix as u32))))
}

/// `BigInt.prototype.valueOf()`.
pub fn bigint_value_of(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let x = bigint_arg(args, 0, ctx, "prototype.valueOf")?;
    Ok(Value::BigInt(x.to_decimal().into()))
}

pub fn unsupported_shared_array_buffer(
    _args: &[Value],
    _ctx: &mut BuiltinContext,
) -> Result<Value, BuiltinError> {
    Err(BuiltinError::Throw(Value::String(
        JsStr::from("TypeError: SharedArrayBuffer is not supported".to_string(),
    ))))
}

pub fn unsupported_atomics(
    _args: &[Value],
    _ctx: &mut BuiltinContext,
) -> Result<Value, BuiltinError> {
    Err(BuiltinError::Throw(Value::String(
        JsStr::from("TypeError: Atomics operation is not supported".to_string(),
    ))))
}
