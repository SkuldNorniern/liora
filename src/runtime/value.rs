use std::fmt;

use super::js_str::JsStr;

/// A bound function: its target is never itself bound.
#[derive(Debug, Clone)]
pub struct BoundFunction {
    pub target: Value,
    pub this: Value,
    pub args: Vec<Value>,
    /// The heap object with its own properties. It is also its identity.
    pub object: usize,
}

impl PartialEq for BoundFunction {
    fn eq(&self, other: &BoundFunction) -> bool {
        self.object == other.object
    }
}

/// Compiled code reads these: the variant's number is the first byte, its first field follows at the
/// field's own alignment, and the variants from `String` on are the ones a plain copy cannot share.
#[derive(Debug, Clone, PartialEq)]
#[repr(u8)]
pub enum Value {
    Undefined,
    Null,
    Bool(bool),
    Int(i32),
    Number(f64),
    Symbol(usize),
    Object(usize),
    Array(usize),
    Map(usize),
    Set(usize),
    Date(usize),
    Function(usize),
    DynamicFunction(usize),
    /// The builtin in the low half and its realm in the high half.
    Builtin(u32),
    /// Index into heap.generator_states
    Generator(usize),
    /// Index into heap.promises
    Promise(usize),
    /// Only in a frame's local slots: the variable lives in this capture cell.
    Cell(usize),
    /// Only in a variable's slot: a `let`, `const` or `class` binding that has not been initialized.
    Uninit,
    String(JsStr),
    /// Its decimal digits.
    BigInt(JsStr),
    /// (binds_function_target, builtin_id, bound_value)
    /// binds_function_target=true: call.bind(target) binds Function.prototype.call target
    /// binds_function_target=false: method.bind(this_val) binds normal this receiver
    BoundBuiltin(bool, u32, Box<Value>),
    /// What a script's `bind` returned.
    BoundFunction(std::rc::Rc<BoundFunction>),
}

const _: () = assert!(std::mem::size_of::<Value>() == 16 && std::mem::size_of::<Option<Value>>() == 16);

impl Value {
    /// The number of the variant, which a value starts with.
    #[inline(always)]
    pub(crate) fn tag(&self) -> i64 {
        // SAFETY: the enum's representation begins with its tag.
        i64::from(unsafe { *(&raw const *self).cast::<u8>() })
    }

    /// The text of a string, or what `Display` writes for any other value.
    pub fn text(&self) -> JsStr {
        match self {
            Value::String(text) | Value::BigInt(text) => text.clone(),
            other => JsStr::from(other.to_string()),
        }
    }

    pub fn to_i64(&self) -> i64 {
        match self {
            Value::Int(n) => *n as i64,
            Value::Number(n) => *n as i64,
            Value::BigInt(s) => s.parse().unwrap_or(0),
            Value::Bool(b) => i64::from(*b),
            _ => 0,
        }
    }

    /// ECMAScript ToInt32: ToNumber, then modulo 2^32 into the signed range
    /// (NaN and the infinities are 0).
    pub fn to_i32(&self) -> i32 {
        match self {
            Value::Int(n) => *n,
            Value::Bool(b) => i32::from(*b),
            Value::Number(n) => f64_to_int32(*n),
            other => f64_to_int32(crate::runtime::builtins::to_number(other)),
        }
    }

    /// Whether scripts see no object here.
    #[inline]
    pub(crate) fn is_primitive(&self) -> bool {
        matches!(
            self,
            Value::Undefined | Value::Null | Value::Bool(_) | Value::Int(_) | Value::Number(_) | Value::Symbol(_) | Value::String(_) | Value::BigInt(_)
        )
    }

    pub fn is_object(&self) -> bool {
        matches!(self, Value::Object(_))
    }

    pub fn is_array(&self) -> bool {
        matches!(self, Value::Array(_))
    }

    pub fn is_map(&self) -> bool {
        matches!(self, Value::Map(_))
    }

    pub fn is_set(&self) -> bool {
        matches!(self, Value::Set(_))
    }

    pub fn as_object_id(&self) -> Option<usize> {
        match self {
            Value::Object(id) => Some(*id),
            _ => None,
        }
    }

    pub fn as_array_id(&self) -> Option<usize> {
        match self {
            Value::Array(id) => Some(*id),
            _ => None,
        }
    }

    pub fn as_map_id(&self) -> Option<usize> {
        match self {
            Value::Map(id) => Some(*id),
            _ => None,
        }
    }

    pub fn as_set_id(&self) -> Option<usize> {
        match self {
            Value::Set(id) => Some(*id),
            _ => None,
        }
    }

    pub fn is_date(&self) -> bool {
        matches!(self, Value::Date(_))
    }

    pub fn as_date_id(&self) -> Option<usize> {
        match self {
            Value::Date(id) => Some(*id),
            _ => None,
        }
    }

    pub fn as_symbol_id(&self) -> Option<usize> {
        match self {
            Value::Symbol(id) => Some(*id),
            _ => None,
        }
    }

    pub fn type_name_for_error(&self) -> &'static str {
        match self {
            Value::Undefined | Value::Uninit => "undefined",
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Int(_) | Value::Number(_) => "number",
            Value::BigInt(_) => "bigint",
            Value::String(_) => "string",
            Value::Symbol(_) => "symbol",
            Value::Object(_) => "object",
            Value::Array(_) => "array",
            Value::Map(_) => "map",
            Value::Set(_) => "set",
            Value::Date(_) => "date",
            Value::Function(_)
            | Value::DynamicFunction(_)
            | Value::Builtin(_)
            | Value::BoundBuiltin(_, _, _)
            | Value::BoundFunction(_) => "function",
            Value::Generator(_) => "object",
            Value::Promise(_) | Value::Cell(_) => "object",
        }
    }
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::Undefined | Value::Uninit => write!(f, "undefined"),
            Value::Null => write!(f, "null"),
            Value::Bool(b) => write!(f, "{}", b),
            Value::Int(n) => write!(f, "{}", n),
            Value::Number(n) => f.write_str(&number_to_js_string(*n)),
            Value::BigInt(s) => write!(f, "{}n", s),
            Value::String(s) => write!(f, "{}", s),
            Value::Symbol(_) => write!(f, "Symbol()"),
            Value::Object(_) => write!(f, "[object Object]"),
            Value::Array(_) => write!(f, "[object Array]"),
            Value::Map(_) => write!(f, "[object Map]"),
            Value::Set(_) => write!(f, "[object Set]"),
            Value::Date(_) => write!(f, "[object Date]"),
            Value::Function(_)
            | Value::DynamicFunction(_)
            | Value::Builtin(_)
            | Value::BoundBuiltin(_, _, _)
            | Value::BoundFunction(_) => {
                write!(f, "[object Function]")
            }
            Value::Generator(_) => write!(f, "[object Generator]"),
            Value::Promise(_) | Value::Cell(_) => write!(f, "[object Promise]"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn value_equality() {
        assert_eq!(Value::Undefined, Value::Undefined);
        assert_eq!(Value::Int(42), Value::Int(42));
        assert_ne!(Value::Int(1), Value::Int(2));
    }
}

/// `Number::toString(10)`: the shortest digits that round-trip, laid out
/// as the spec says (plain up to 21 digits, exponent form beyond, and for
/// magnitudes below 1e-6).
/// The shortest digits that read back as `n` (positive, finite), and the
/// decimal exponent of the first one. Of several strings that short, the
/// one closest to `n`, ties going to the even one (ECMAScript Number::toString).
fn shortest_digits(n: f64) -> (String, i32) {
    let shortest = format!("{n:e}");
    let (mantissa, exponent) = shortest.split_once('e').unwrap_or((&shortest, "0"));
    let k = mantissa.chars().filter(char::is_ascii_digit).count();
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let fraction = exact_fraction_digits(n);
    if fraction == 0 || fraction as i64 + i64::from(exponent) != k as i64 {
        return (mantissa.chars().filter(char::is_ascii_digit).collect(), exponent);
    }
    shortest_digits_by_rounding(n, k)
}

/// How many digits after the point the exact decimal expansion of a finite non-negative value has.
pub(crate) fn exact_fraction_digits(abs: f64) -> usize {
    let bits = abs.to_bits();
    let biased = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1u64 << 52) - 1);
    if fraction == 0 && biased == 0 {
        return 0;
    }
    let (mantissa, exponent) = if biased == 0 { (fraction, -1074) } else { (fraction | (1u64 << 52), biased - 1075) };
    let lowest = exponent + mantissa.trailing_zeros() as i32;
    (-lowest).clamp(0, 1100) as usize
}

/// The `k` digits nearest `n` taken from its exact expansion, a tie going to the even one.
fn shortest_digits_by_rounding(n: f64, k: usize) -> (String, i32) {
    // Enough digits to be exact for any decision that matters here.
    let wide = format!("{n:.80e}");
    let (mantissa, exponent) = wide.split_once('e').unwrap_or((&wide, "0"));
    let mut exponent: i32 = exponent.parse().unwrap_or(0);
    let all: Vec<u8> = mantissa.bytes().filter(u8::is_ascii_digit).map(|b| b - b'0').collect();
    let (head, rest) = all.split_at(k.min(all.len()));
    let mut digits = head.to_vec();
    let round_up = match rest.first() {
        Some(d) if *d > 5 => true,
        Some(5) => rest[1..].iter().any(|d| *d != 0) || digits.last().is_some_and(|d| d % 2 == 1),
        _ => false,
    };
    if round_up {
        let mut i = digits.len();
        loop {
            if i == 0 {
                digits.insert(0, 1);
                digits.pop();
                exponent += 1;
                break;
            }
            i -= 1;
            if digits[i] == 9 {
                digits[i] = 0;
            } else {
                digits[i] += 1;
                break;
            }
        }
    }
    while digits.len() > 1 && digits.last() == Some(&0) {
        digits.pop();
    }
    (digits.iter().map(|d| char::from(b'0' + d)).collect(), exponent)
}

pub fn number_to_js_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".to_string();
    }
    if n == 0.0 {
        return "0".to_string();
    }
    if n.is_infinite() {
        return if n > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    if n.fract() == 0.0 && n.abs() < 9007199254740992.0 {
        return (n as i64).to_string();
    }
    let sign = if n < 0.0 { "-" } else { "" };
    // `{:e}` gives the shortest round-trip digits: `d.ddde±x`.
    let (digits, exponent) = shortest_digits(n.abs());
    let k = digits.len() as i32;
    let point = exponent + 1;
    let body = if k <= point && point <= 21 {
        format!("{digits}{}", "0".repeat((point - k) as usize))
    } else if 0 < point && point <= 21 {
        format!("{}.{}", &digits[..point as usize], &digits[point as usize..])
    } else if -6 < point && point <= 0 {
        format!("0.{}{digits}", "0".repeat((-point) as usize))
    } else {
        let e = point - 1;
        let e_sign = if e < 0 { '-' } else { '+' };
        if k == 1 {
            format!("{digits}e{e_sign}{}", e.abs())
        } else {
            format!("{}.{}e{e_sign}{}", &digits[..1], &digits[1..], e.abs())
        }
    };
    format!("{sign}{body}")
}

#[cfg(test)]
mod number_string_tests {
    use super::number_to_js_string as js;

    #[test]
    fn shortest_digits_agree_with_rounding_exact_expansion() {
        let mut state = 0x9E3779B97F4A7C15u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for round in 0..400_000 {
            let n = match round % 4 {
                0 => f64::from_bits(next() & 0x7fff_ffff_ffff_ffff),
                1 => (next() % 100_000_000) as f64 / 10f64.powi((next() % 12) as i32),
                2 => (next() % 1_000_000) as f64 / 1024.0,
                _ => (next() % 10_000_000_000) as f64 * 0.001,
            };
            if !n.is_finite() || n == 0.0 {
                continue;
            }
            let shortest = format!("{n:e}");
            let (mantissa, _) = shortest.split_once('e').unwrap();
            let k = mantissa.chars().filter(char::is_ascii_digit).count();
            assert_eq!(super::shortest_digits(n), super::shortest_digits_by_rounding(n, k), "{n:e}");
        }
    }

    #[test]
    fn numbers_print_as_javascript_does() {
        assert_eq!(js(f64::INFINITY), "Infinity");
        assert_eq!(js(f64::NEG_INFINITY), "-Infinity");
        assert_eq!(js(-0.0), "0");
        assert_eq!(js(1.5), "1.5");
        assert_eq!(js(524288.00048828125), "524288.0004882812");
        assert_eq!(js(9007199254740991.0 * 2147483647.0), "1.9342813104826865e+25");
        assert_eq!(js(0.1 + 0.2), "0.30000000000000004");
        assert_eq!(js(0.1 + 0.2), "0.30000000000000004");
        assert_eq!(js(1e21), "1e+21");
        assert_eq!(js(123456789012345680000.0), "123456789012345680000");
        assert_eq!(js(1e-7), "1e-7");
        assert_eq!(js(0.000001), "0.000001");
        assert_eq!(js(-2.5e-10), "-2.5e-10");
        assert_eq!(js(4294967296.0), "4294967296");
    }
}

/// ToInt32 of a number.
pub fn f64_to_int32(n: f64) -> i32 {
    if !n.is_finite() {
        return 0;
    }
    let wrapped = n.trunc().rem_euclid(4_294_967_296.0);
    (if wrapped >= 2_147_483_648.0 { wrapped - 4_294_967_296.0 } else { wrapped }) as i32
}

#[cfg(test)]
mod js_str_tests {
    use super::{JsStr, Value};

    #[test]
    fn cloning_a_string_value_shares_the_text() {
        let a = Value::String(JsStr::from("shared text"));
        let b = a.clone();
        match (&a, &b) {
            (Value::String(x), Value::String(y)) => assert!(JsStr::ptr_eq(x, y)),
            _ => panic!("expected strings"),
        }
        assert_eq!(a, b);
    }

    #[test]
    fn string_payload_derefs_to_text() {
        let s = JsStr::from(String::from("abc"));
        assert_eq!(s.len(), 3);
        assert_eq!(&*s, "abc");
        assert_eq!(s.to_string(), "abc");
    }
}
