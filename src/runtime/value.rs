use std::fmt;
use std::ops::Deref;
use std::rc::Rc;

/// Immutable, cheaply clonable JavaScript string text (UTF-8 backed).
/// Cloning bumps a reference count; the bytes are shared.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct JsStr(Rc<str>);

impl JsStr {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether two handles share the same allocation.
    pub fn ptr_eq(a: &JsStr, b: &JsStr) -> bool {
        Rc::ptr_eq(&a.0, &b.0)
    }
}

impl Deref for JsStr {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for JsStr {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::borrow::Borrow<str> for JsStr {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl From<String> for JsStr {
    fn from(s: String) -> Self {
        JsStr(Rc::from(s))
    }
}

impl From<&String> for JsStr {
    fn from(s: &String) -> Self {
        JsStr(Rc::from(s.as_str()))
    }
}

impl From<&str> for JsStr {
    fn from(s: &str) -> Self {
        JsStr(Rc::from(s))
    }
}

impl From<JsStr> for String {
    fn from(s: JsStr) -> String {
        s.0.to_string()
    }
}

impl fmt::Display for JsStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for JsStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&*self.0, f)
    }
}

impl PartialEq<str> for JsStr {
    fn eq(&self, other: &str) -> bool {
        &*self.0 == other
    }
}

impl PartialEq<&str> for JsStr {
    fn eq(&self, other: &&str) -> bool {
        &*self.0 == *other
    }
}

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

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Undefined,
    Null,
    Bool(bool),
    Int(i32),
    Number(f64),
    BigInt(String),
    String(JsStr),
    Symbol(usize),
    Object(usize),
    Array(usize),
    Map(usize),
    Set(usize),
    Date(usize),
    Function(usize),
    DynamicFunction(usize),
    Builtin(u16),
    /// (builtin_id, bound_value, binds_function_target)
    /// binds_function_target=true: call.bind(target) binds Function.prototype.call target
    /// binds_function_target=false: method.bind(this_val) binds normal this receiver
    BoundBuiltin(u16, Box<Value>, bool),
    /// What a script's `bind` returned.
    BoundFunction(std::rc::Rc<BoundFunction>),
    /// Index into heap.generator_states
    Generator(usize),
    /// Index into heap.promises
    Promise(usize),
}

impl Value {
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
            Value::Undefined => "undefined",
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
            Value::Promise(_) => "object",
        }
    }
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::Undefined => write!(f, "undefined"),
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
            Value::Promise(_) => write!(f, "[object Promise]"),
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
    let (mantissa, _) = shortest.split_once('e').unwrap_or((&shortest, "0"));
    let k = mantissa.chars().filter(char::is_ascii_digit).count();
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
