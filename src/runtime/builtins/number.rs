use crate::runtime::JsStr;
use super::{number_to_value, to_number, to_text};
use crate::runtime::{Heap, Value};

#[inline(always)]
fn number_arg_as_f64(value: Option<&Value>) -> Option<f64> {
    match value {
        Some(Value::Int(number)) => Some(*number as f64),
        Some(Value::Number(number)) => Some(*number),
        _ => None,
    }
}

/// `Number(value)`: objects convert first, which may run script, and a symbol throws.
pub fn number_converting(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    if let Some(Value::Object(id)) = args.first()
        && matches!(ctx.heap.wrapped_primitive(*id), Some(Value::Symbol(_)))
        && matches!(ctx.heap.get_prop(*id, "Symbol.toPrimitive"), Value::Builtin(_))
    {
        return Err(throw_error("Cannot convert a Symbol value to a number", ctx, true));
    }
    let converted = super::native_call::with_primitives_if_needed(args, super::native_call::Hint::Number, number, ctx.heap);
    if matches!(args.first(), Some(Value::Symbol(_))) {
        return Err(throw_error("Cannot convert a Symbol value to a number", ctx, true));
    }
    converted
}

pub fn number(args: &[Value], heap: &mut Heap) -> Value {
    // `Number()` with no argument is +0; `Number(undefined)` is NaN.
    let Some(value) = args.first() else { return Value::Int(0) };
    // Arrays convert through their string form (ToPrimitive).
    let n = match value {
        Value::Array(id) => {
            let mut text = crate::runtime::js_str::TextBuilder::default();
            super::array::join_elements(heap, *id, &JsStr::from(","), &mut Vec::new(), &mut text);
            let text = text.finish();
            to_number(&Value::String(JsStr::from(text)))
        }
        Value::BigInt(digits) => digits.to_string().parse().unwrap_or(f64::NAN),
        _ => to_number(value),
    };
    number_to_value(n)
}

pub fn parse_int(args: &[Value], _heap: &mut Heap) -> Value {
    let input = args.first().map(to_text).unwrap_or_default();
    let input = input.trim_start_matches(crate::runtime::regex::is_space);

    let (input, sign) = if let Some(stripped) = input.strip_prefix('-') {
        (stripped, -1.0)
    } else if let Some(stripped) = input.strip_prefix('+') {
        (stripped, 1.0)
    } else {
        (input, 1.0)
    };

    let mut radix = match args.get(1).map(to_number) {
        Some(radix_value) if radix_value.is_finite() && radix_value != 0.0 => {
            radix_value.trunc() as i32
        }
        _ => 0,
    };

    if radix != 0 && !(2..=36).contains(&radix) {
        return Value::Number(f64::NAN);
    }

    let mut digits = input;
    if (radix == 0 || radix == 16) && (digits.starts_with("0x") || digits.starts_with("0X")) {
        radix = 16;
        digits = &digits[2..];
    }
    if radix == 0 {
        radix = 10;
    }

    let mut number = 0.0f64;
    let mut consumed_digit = false;
    for digit_char in digits.chars() {
        let Some(digit) = digit_char.to_digit(36) else {
            break;
        };
        if digit >= radix as u32 {
            break;
        }
        consumed_digit = true;
        number = number * (radix as f64) + digit as f64;
    }

    if !consumed_digit {
        return Value::Number(f64::NAN);
    }

    number_to_value(number * sign)
}

pub fn number_is_nan(args: &[Value], _heap: &mut Heap) -> Value {
    let result = matches!(args.first(), Some(Value::Number(number)) if number.is_nan());
    Value::Bool(result)
}

pub fn global_is_nan(args: &[Value], _heap: &mut Heap) -> Value {
    let n = args.first().map(to_number).unwrap_or(f64::NAN);
    Value::Bool(n.is_nan())
}

pub fn number_is_finite(args: &[Value], _heap: &mut Heap) -> Value {
    let result = number_arg_as_f64(args.first()).is_some_and(f64::is_finite);
    Value::Bool(result)
}

pub fn global_is_finite(args: &[Value], _heap: &mut Heap) -> Value {
    let n = args.first().map(to_number).unwrap_or(f64::NAN);
    Value::Bool(n.is_finite())
}

pub fn parse_float(args: &[Value], _heap: &mut Heap) -> Value {
    let input = args.first().map(to_text).unwrap_or_default();
    let input = input.trim_start_matches(crate::runtime::regex::is_space);

    if input.starts_with("-Infinity") {
        return number_to_value(f64::NEG_INFINITY);
    }
    if input.starts_with("+Infinity") || input.starts_with("Infinity") {
        return number_to_value(f64::INFINITY);
    }

    let bytes = input.as_bytes();
    let mut index = 0usize;
    if index < bytes.len() && (bytes[index] == b'+' || bytes[index] == b'-') {
        index += 1;
    }

    let integer_start = index;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    let mut has_digits = index > integer_start;

    if index < bytes.len() && bytes[index] == b'.' {
        index += 1;
        let fraction_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        has_digits |= index > fraction_start;
    }

    if !has_digits {
        return Value::Number(f64::NAN);
    }

    let exponent_start = index;
    if index < bytes.len() && (bytes[index] == b'e' || bytes[index] == b'E') {
        let mut exponent_index = index + 1;
        if exponent_index < bytes.len()
            && (bytes[exponent_index] == b'+' || bytes[exponent_index] == b'-')
        {
            exponent_index += 1;
        }
        let exponent_digits_start = exponent_index;
        while exponent_index < bytes.len() && bytes[exponent_index].is_ascii_digit() {
            exponent_index += 1;
        }
        if exponent_index > exponent_digits_start {
            index = exponent_index;
        } else {
            index = exponent_start;
        }
    }

    let parsed = input[..index].parse::<f64>().unwrap_or(f64::NAN);
    number_to_value(parsed)
}

pub fn is_integer(args: &[Value], _heap: &mut Heap) -> Value {
    let Some(n) = number_arg_as_f64(args.first()) else {
        return Value::Bool(false);
    };
    Value::Bool(n.is_finite() && n.fract() == 0.0)
}

pub fn is_safe_integer(args: &[Value], _heap: &mut Heap) -> Value {
    let Some(n) = number_arg_as_f64(args.first()) else {
        return Value::Bool(false);
    };
    Value::Bool(
        n.is_finite()
            && n.fract() == 0.0
            && (-9007199254740991.0..=9007199254740991.0).contains(&n),
    )
}

/// `Number.prototype.toString(radix)` once `radix` is converted, which may run script.
pub fn primitive_to_string_converting(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    super::native_call::with_primitive_at(args, 1, super::native_call::Hint::Number, primitive_to_string, ctx)
}

/// `Number.prototype.toString(radix)`.
pub fn primitive_to_string(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    let number = this_number(args, ctx)?;
    let radix = match args.get(1) {
        None | Some(Value::Undefined) => 10,
        Some(value) => to_integer(to_number(value)) as i64,
    };
    let args = [number_value(number)];
    if radix == 10 {
        let text = match args.first() {
            Some(Value::Int(n)) => crate::runtime::value::number_to_js_string(f64::from(*n)),
            Some(Value::Number(n)) => crate::runtime::value::number_to_js_string(*n),
            other => other.map(to_text).unwrap_or_default(),
        };
        return Ok(Value::String(JsStr::from(text)));
    }
    if !(2..=36).contains(&radix) {
        return Err(super::BuiltinError::Throw(super::error::range_error(
            &[Value::String(JsStr::from("toString() radix must be between 2 and 36".to_string()))],
            ctx.heap,
        )));
    }
    let n = args.first().map(to_number).unwrap_or(f64::NAN);
    Ok(Value::String(JsStr::from(to_radix_string(n, radix as u32))))
}

/// A number in another base: integer digits exactly, then up to 52
/// fraction digits, trailing zeros dropped.
fn to_radix_string(n: f64, radix: u32) -> String {
    if !n.is_finite() {
        return crate::runtime::value::number_to_js_string(n);
    }
    let negative = n < 0.0;
    let n = n.abs();
    let mut integer = n.trunc();
    let mut fraction = n - integer;
    let mut digits = Vec::new();
    if integer == 0.0 {
        digits.push('0');
    }
    while integer >= 1.0 {
        let digit = (integer % f64::from(radix)) as u32;
        digits.push(std::char::from_digit(digit, radix).unwrap_or('0'));
        integer = (integer / f64::from(radix)).trunc();
    }
    digits.reverse();
    let mut out: String = digits.into_iter().collect();
    if fraction > 0.0 {
        out.push('.');
        for _ in 0..52 {
            fraction *= f64::from(radix);
            let digit = fraction.trunc() as u32;
            out.push(std::char::from_digit(digit, radix).unwrap_or('0'));
            fraction -= f64::from(digit);
            if fraction <= 0.0 {
                break;
            }
        }
        while out.ends_with('0') {
            out.pop();
        }
    }
    if negative { format!("-{out}") } else { out }
}

pub fn primitive_value_of(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    this_number(args, ctx).map(number_value)
}

type BuiltinResult = Result<Value, super::BuiltinError>;

/// The receiver of a Number.prototype method, as `args[0]`.
fn this_number(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<f64, super::BuiltinError> {
    match args.first() {
        Some(Value::Int(n)) => Ok(f64::from(*n)),
        Some(Value::Number(n)) => Ok(*n),
        Some(Value::Object(id)) if matches!(ctx.heap.wrapped_primitive(*id), Some(Value::Int(_) | Value::Number(_))) => {
            Ok(super::to_number(&ctx.heap.wrapped_primitive(*id).unwrap_or(Value::Undefined)))
        }
        _ => Err(throw_error(
            "Number.prototype method called on a non-number receiver",
            ctx,
            true,
        )),
    }
}

fn number_value(number: f64) -> Value {
    super::number_to_value(number)
}

fn throw_error(message: &str, ctx: &mut super::BuiltinContext, type_error: bool) -> super::BuiltinError {
    let args = [Value::String(JsStr::from(message.to_string()))];
    let error = if type_error {
        super::error::type_error(&args, ctx.heap)
    } else {
        super::error::range_error(&args, ctx.heap)
    };
    super::BuiltinError::Throw(error)
}

/// ToIntegerOrInfinity on an already converted number.
fn to_integer(n: f64) -> f64 {
    if n.is_nan() { 0.0 } else { n.trunc() }
}

/// Argument at `index` converted with ToNumber, or `None` when absent or undefined.
fn optional_number_arg(args: &[Value], index: usize) -> Option<f64> {
    match args.get(index) {
        None | Some(Value::Undefined) => None,
        Some(value) => Some(to_number(value)),
    }
}

use crate::runtime::value::exact_fraction_digits;

/// Exact decimal digits of a finite non-negative value, with the count of integer digits.
/// 1100 fraction digits is enough for every binary64 value (the smallest subnormal has 1074).
fn exact_fixed_digits(abs: f64, wanted: usize) -> (Vec<u8>, usize) {
    let text = format!("{abs:.precision$}", precision = exact_fraction_digits(abs));
    let int_len = text.find('.').unwrap_or(text.len());
    let mut digits: Vec<u8> = text.bytes().filter(u8::is_ascii_digit).collect();
    if digits.len() < int_len + wanted {
        digits.resize(int_len + wanted, b'0');
    }
    (digits, int_len)
}

/// Exact significant digits of a finite non-negative value and its decimal exponent,
/// so that the value is `d[0].d[1..] * 10^exponent`.
fn exact_exponent_digits(abs: f64, wanted: usize) -> (Vec<u8>, i32) {
    let precision = exact_fraction_digits(abs) + if abs >= 1.0 { abs.log10() as usize + 1 } else { 0 };
    let text = format!("{abs:.precision$e}");
    let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    let mut digits: Vec<u8> = mantissa.bytes().filter(u8::is_ascii_digit).collect();
    if digits.len() < wanted {
        digits.resize(wanted, b'0');
    }
    (digits, exponent.parse().unwrap_or(0))
}

/// Keep the first `keep` ASCII digits, rounding half up. Returns the digits and whether
/// a carry added a leading digit.
fn round_digits(mut digits: Vec<u8>, keep: usize) -> (Vec<u8>, bool) {
    let round_up = digits.get(keep).is_some_and(|&d| d >= b'5');
    digits.truncate(keep);
    if !round_up {
        return (digits, false);
    }
    for i in (0..keep).rev() {
        if digits[i] == b'9' {
            digits[i] = b'0';
        } else {
            digits[i] += 1;
            return (digits, false);
        }
    }
    digits.insert(0, b'1');
    (digits, true)
}

fn ascii(digits: &[u8]) -> String {
    String::from_utf8_lossy(digits).into_owned()
}

fn exponent_suffix(exponent: i32) -> String {
    format!("e{}{}", if exponent < 0 { '-' } else { '+' }, exponent.abs())
}

/// `toFixed` of a finite non-negative value below 1e21 by exact integer arithmetic: the value is
/// `mantissa * 2^exponent`, scaled by `10^fraction_digits` and rounded half up.
fn fixed_with_integers(abs: f64, fraction_digits: usize) -> Option<String> {
    if fraction_digits > 22 {
        return None;
    }
    let bits = abs.to_bits();
    let biased = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1u64 << 52) - 1);
    let (mantissa, exponent) = if biased == 0 { (fraction, -1074) } else { (fraction | (1u64 << 52), biased - 1075) };
    let scale = 10u128.pow(fraction_digits as u32);
    let scaled = if exponent >= 0 {
        if exponent > 70 {
            return None;
        }
        let whole = u128::from(mantissa) << exponent;
        whole.checked_mul(scale)?
    } else {
        let shift = (-exponent) as u32;
        if shift >= 128 {
            0
        } else {
            (u128::from(mantissa) * scale + (1u128 << (shift - 1))) >> shift
        }
    };
    let mut digits = scaled.to_string();
    if fraction_digits == 0 {
        return Some(digits);
    }
    if digits.len() <= fraction_digits {
        digits.insert_str(0, &"0".repeat(fraction_digits + 1 - digits.len()));
    }
    digits.insert(digits.len() - fraction_digits, '.');
    Some(digits)
}

/// `Number.prototype.toFixed(fractionDigits)`.
pub fn to_fixed(args: &[Value], ctx: &mut super::BuiltinContext) -> BuiltinResult {
    let x = this_number(args, ctx)?;
    let fraction_digits = to_integer(optional_number_arg(args, 1).unwrap_or(0.0));
    if !(0.0..=100.0).contains(&fraction_digits) {
        return Err(throw_error("toFixed() digits argument must be between 0 and 100", ctx, false));
    }
    if !x.is_finite() || x.abs() >= 1e21 {
        return Ok(Value::String(JsStr::from(crate::runtime::value::number_to_js_string(x))));
    }
    let fraction_digits = fraction_digits as usize;
    if let Some(fixed) = fixed_with_integers(x.abs(), fraction_digits) {
        return Ok(Value::String(JsStr::from(if x < 0.0 { format!("-{fixed}") } else { fixed })));
    }
    let (digits, int_len) = exact_fixed_digits(x.abs(), fraction_digits);
    let (digits, carry) = round_digits(digits, int_len + fraction_digits);
    let text = ascii(&digits);
    let (int_part, frac_part) = text.split_at(int_len + usize::from(carry));
    let mut out = String::new();
    if x < 0.0 {
        out.push('-');
    }
    out.push_str(int_part);
    if fraction_digits > 0 {
        out.push('.');
        out.push_str(frac_part);
    }
    Ok(Value::String(JsStr::from(out)))
}

/// `Number.prototype.toExponential(fractionDigits)`.
pub fn to_exponential(args: &[Value], ctx: &mut super::BuiltinContext) -> BuiltinResult {
    let x = this_number(args, ctx)?;
    let fraction_arg = optional_number_arg(args, 1);
    if !x.is_finite() {
        return Ok(Value::String(JsStr::from(crate::runtime::value::number_to_js_string(x))));
    }
    let sign = if x < 0.0 { "-" } else { "" };
    let abs = x.abs();
    let Some(fraction_arg) = fraction_arg else {
        // Shortest round-trip digits, as many as the value needs.
        let text = format!("{abs:e}");
        let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
        let exponent: i32 = exponent.parse().unwrap_or(0);
        return Ok(Value::String(JsStr::from(format!(
            "{sign}{mantissa}{}",
            exponent_suffix(exponent)
        ))));
    };
    let fraction_digits = to_integer(fraction_arg);
    if !(0.0..=100.0).contains(&fraction_digits) {
        return Err(throw_error("toExponential() argument must be between 0 and 100", ctx, false));
    }
    let fraction_digits = fraction_digits as usize;
    let (digits, mut exponent) = exact_exponent_digits(abs, fraction_digits + 1);
    let keep = fraction_digits + 1;
    let (digits, carry) = round_digits(digits, keep);
    let mut digits = digits;
    if carry {
        exponent += 1;
        digits.truncate(keep);
    }
    let text = ascii(&digits);
    let mut out = format!("{sign}{}", &text[..1]);
    if fraction_digits > 0 {
        out.push('.');
        out.push_str(&text[1..]);
    }
    out.push_str(&exponent_suffix(exponent));
    Ok(Value::String(JsStr::from(out)))
}

/// `Number.prototype.toPrecision(precision)`.
pub fn to_precision(args: &[Value], ctx: &mut super::BuiltinContext) -> BuiltinResult {
    let x = this_number(args, ctx)?;
    let Some(precision) = optional_number_arg(args, 1) else {
        return Ok(Value::String(JsStr::from(crate::runtime::value::number_to_js_string(x))));
    };
    let precision = to_integer(precision);
    if !x.is_finite() {
        return Ok(Value::String(JsStr::from(crate::runtime::value::number_to_js_string(x))));
    }
    if !(1.0..=100.0).contains(&precision) {
        return Err(throw_error("toPrecision() argument must be between 1 and 100", ctx, false));
    }
    let precision = precision as usize;
    let sign = if x < 0.0 { "-" } else { "" };
    let abs = x.abs();
    let (digits, mut exponent) = if abs == 0.0 {
        (vec![b'0'; precision], 0)
    } else {
        let (digits, exponent) = exact_exponent_digits(abs, precision);
        let (digits, carry) = round_digits(digits, precision);
        let mut digits = digits;
        let mut exponent = exponent;
        if carry {
            exponent += 1;
            digits.truncate(precision);
        }
        (digits, exponent)
    };
    let text = ascii(&digits);
    let precision_i = precision as i32;
    let body = if exponent < -6 || exponent >= precision_i {
        let mut out = text[..1].to_string();
        if precision > 1 {
            out.push('.');
            out.push_str(&text[1..]);
        }
        out.push_str(&exponent_suffix(exponent));
        out
    } else if exponent == precision_i - 1 {
        text
    } else if exponent >= 0 {
        let split = exponent as usize + 1;
        format!("{}.{}", &text[..split], &text[split..])
    } else {
        format!("0.{}{}", "0".repeat((-exponent - 1) as usize), text)
    };
    Ok(Value::String(JsStr::from(format!("{sign}{body}"))))
}

/// `Number.prototype.toLocaleString()` for en-US: grouped integer digits and up to
/// three fraction digits.
pub fn to_locale_string(args: &[Value], ctx: &mut super::BuiltinContext) -> BuiltinResult {
    let x = this_number(args, ctx)?;
    if x.is_nan() {
        return Ok(Value::String(JsStr::from("NaN".to_string())));
    }
    let sign = if x < 0.0 { "-" } else { "" };
    if x.is_infinite() {
        return Ok(Value::String(JsStr::from(format!("{sign}\u{221e}"))));
    }
    let shortest = format!("{}", x.abs());
    let (int_text, frac_text) = shortest.split_once('.').unwrap_or((&shortest, ""));
    let frac_padded = format!("{frac_text:0<3}");
    let mut all = int_text.as_bytes().to_vec();
    all.extend_from_slice(frac_padded.as_bytes());
    let (digits, carry) = round_digits(all, int_text.len() + 3);
    let text = ascii(&digits);
    let (int_part, frac_part) = text.split_at(int_text.len() + usize::from(carry));
    let frac_part = frac_part.trim_end_matches('0');

    let mut grouped = String::new();
    for (i, ch) in int_part.chars().enumerate() {
        if i > 0 && (int_part.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    let mut out = format!("{sign}{grouped}");
    if !frac_part.is_empty() {
        out.push('.');
        out.push_str(frac_part);
    }
    Ok(Value::String(JsStr::from(out)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_of_a_bigint_is_its_value() {
        let mut heap = Heap::new();
        assert_eq!(number(&[Value::BigInt("3".into())], &mut heap), Value::Int(3));
        assert_eq!(number(&[Value::BigInt("-18446744073709551616".into())], &mut heap), Value::Number(-18446744073709551616.0));
    }

    #[test]
    fn number_of_array_uses_string_form() {
        let mut heap = Heap::new();
        let empty = heap.alloc_array();
        assert_eq!(number(&[Value::Array(empty)], &mut heap), Value::Int(0));
        let one = heap.alloc_array();
        heap.array_push(one, Value::Int(5));
        assert_eq!(number(&[Value::Array(one)], &mut heap), Value::Int(5));
    }

    #[test]
    fn is_integer_returns_true_for_integers() {
        let mut heap = Heap::new();
        assert_eq!(is_integer(&[Value::Int(42)], &mut heap), Value::Bool(true));
        assert_eq!(
            is_integer(&[Value::Number(3.0)], &mut heap),
            Value::Bool(true)
        );
    }

    #[test]
    fn is_integer_returns_false_for_non_integers() {
        let mut heap = Heap::new();
        assert_eq!(
            is_integer(&[Value::Number(3.14)], &mut heap),
            Value::Bool(false)
        );
        assert_eq!(
            is_integer(&[Value::Number(f64::NAN)], &mut heap),
            Value::Bool(false)
        );
        assert_eq!(
            is_integer(&[Value::Number(f64::INFINITY)], &mut heap),
            Value::Bool(false)
        );
        assert_eq!(
            is_integer(&[Value::String(JsStr::from("1".to_string()))], &mut heap),
            Value::Bool(false)
        );
    }

    #[test]
    fn number_is_nan_returns_true_for_nan_only() {
        let mut heap = Heap::new();
        assert_eq!(
            number_is_nan(&[Value::Number(f64::NAN)], &mut heap),
            Value::Bool(true)
        );
        assert_eq!(
            number_is_nan(&[Value::Undefined], &mut heap),
            Value::Bool(false)
        );
    }

    #[test]
    fn global_is_nan_coerces_values() {
        let mut heap = Heap::new();
        assert_eq!(
            global_is_nan(&[Value::Number(1.0)], &mut heap),
            Value::Bool(false)
        );
        assert_eq!(
            global_is_nan(&[Value::Int(0)], &mut heap),
            Value::Bool(false)
        );
        assert_eq!(
            global_is_nan(&[Value::Undefined], &mut heap),
            Value::Bool(true)
        );
    }

    #[test]
    fn number_is_finite_does_not_coerce() {
        let mut heap = Heap::new();
        assert_eq!(
            number_is_finite(&[Value::Number(1.0)], &mut heap),
            Value::Bool(true)
        );
        assert_eq!(
            number_is_finite(&[Value::Int(0)], &mut heap),
            Value::Bool(true)
        );
        assert_eq!(
            number_is_finite(&[Value::String(JsStr::from("1".to_string()))], &mut heap),
            Value::Bool(false)
        );
    }

    #[test]
    fn global_is_finite_coerces_values() {
        let mut heap = Heap::new();
        assert_eq!(
            global_is_finite(&[Value::Number(f64::NAN)], &mut heap),
            Value::Bool(false)
        );
        assert_eq!(
            global_is_finite(&[Value::Number(f64::INFINITY)], &mut heap),
            Value::Bool(false)
        );
        assert_eq!(
            global_is_finite(&[Value::String(JsStr::from("1".to_string()))], &mut heap),
            Value::Bool(true)
        );
    }

    #[test]
    fn parse_int_invalid_or_invalid_radix_returns_nan() {
        let mut heap = Heap::new();
        assert!(matches!(
            parse_int(&[Value::String(JsStr::from("foo".to_string()))], &mut heap),
            Value::Number(number) if number.is_nan()
        ));
        assert!(matches!(
            parse_int(&[Value::String(JsStr::from("10".to_string())), Value::Int(1)], &mut heap),
            Value::Number(number) if number.is_nan()
        ));
    }

    #[test]
    fn parse_int_respects_hex_prefix_with_default_radix() {
        let mut heap = Heap::new();
        assert_eq!(
            parse_int(&[Value::String(JsStr::from("0x10".to_string()))], &mut heap),
            Value::Int(16)
        );
    }

    #[test]
    fn parse_float_handles_infinity_and_invalid_exponent_suffix() {
        let mut heap = Heap::new();
        assert_eq!(
            parse_float(&[Value::String(JsStr::from("Infinity".to_string()))], &mut heap),
            Value::Number(f64::INFINITY)
        );
        assert_eq!(
            parse_float(&[Value::String(JsStr::from("1e".to_string()))], &mut heap),
            Value::Int(1)
        );
    }

    #[test]
    fn number_coercion_handles_trimmed_and_empty_strings() {
        let mut heap = Heap::new();
        assert_eq!(
            number(&[Value::String(JsStr::from(" 42 ".to_string()))], &mut heap),
            Value::Int(42)
        );
        assert_eq!(
            number(&[Value::String(JsStr::from("".to_string()))], &mut heap),
            Value::Int(0)
        );
    }

    #[test]
    fn number_coercion_handles_prefixed_radix_literals() {
        let mut heap = Heap::new();
        assert_eq!(
            number(&[Value::String(JsStr::from("0x10".to_string()))], &mut heap),
            Value::Int(16)
        );
        assert_eq!(
            number(&[Value::String(JsStr::from("0b11".to_string()))], &mut heap),
            Value::Int(3)
        );
        assert_eq!(
            number(&[Value::String(JsStr::from("0o10".to_string()))], &mut heap),
            Value::Int(8)
        );
        assert!(matches!(
            number(&[Value::String(JsStr::from("0x".to_string()))], &mut heap),
            Value::Number(number) if number.is_nan()
        ));
    }

    #[test]
    fn number_without_an_argument_is_zero() {
        let mut heap = Heap::new();
        assert_eq!(number(&[], &mut heap), Value::Int(0));
        assert!(matches!(number(&[Value::Undefined], &mut heap), Value::Number(n) if n.is_nan()));
    }

    #[test]
    fn number_constructor_preserves_negative_zero() {
        let mut heap = Heap::new();
        let value = number(&[Value::String(JsStr::from("-0".to_string()))], &mut heap);
        assert!(
            matches!(value, Value::Number(number) if number == 0.0 && number.is_sign_negative())
        );
    }
}

macro_rules! converting_digits {
    ($($name:ident => $inner:ident;)*) => {
        $(
            pub fn $name(args: &[Value], ctx: &mut super::BuiltinContext) -> BuiltinResult {
                this_number(args, ctx)?;
                if matches!(args.get(1), Some(Value::Symbol(_) | Value::BigInt(_))) {
                    return Err(throw_error("Cannot convert a Symbol or BigInt value to a number", ctx, true));
                }
                super::native_call::with_primitive_at(args, 1, super::native_call::Hint::Number, $inner, ctx)
            }
        )*
    };
}

converting_digits! {
    to_fixed_converting => to_fixed;
    to_exponential_converting => to_exponential;
    to_precision_converting => to_precision;
}

#[cfg(test)]
mod exact_digit_tests {
    use crate::realm::probe::run;

    #[test]
    fn to_fixed_rounds_exact_ties_up() {
        let (printed, _) = run("return [0.5.toFixed(0), 2.5.toFixed(0), 1.45.toFixed(1), 8.345.toFixed(2), (1e21).toFixed(2), (-1.5).toFixed(0), 5e-324.toFixed(3), 0.000001.toFixed(7), (123.456).toFixed(10), 1.005.toFixed(2), 10.235.toFixed(2)].join();");
        assert_eq!(printed, "1,3,1.4,8.35,1e+21,-2,0.000,0.0000010,123.4560000000,1.00,10.23");
    }

    #[test]
    fn digits_beyond_exact_expansion_are_zeros() {
        let (printed, _) = run("return [0.5.toFixed(3), 3273019789845226.5.toFixed(14), 1.5.toExponential(5), 0.25.toPrecision(6), (2 ** 60).toPrecision(30)].join();");
        assert_eq!(printed, "0.500,3273019789845226.50000000000000,1.50000e+0,0.250000,1152921504606846976.00000000000");
    }

    #[test]
    fn to_exponential_and_precision_keep_exact_digits() {
        let (printed, _) = run("return [(1.45).toExponential(1), (123456).toExponential(2), (0.00015).toPrecision(2), (1.25).toPrecision(2), (5e-324).toExponential(2), (255).toPrecision(2), 1e21.toPrecision(3)].join();");
        assert_eq!(printed, "1.4e+0,1.23e+5,0.00015,1.3,4.94e-324,2.6e+2,1.00e+21");
    }
}
