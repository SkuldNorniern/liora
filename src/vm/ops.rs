use crate::runtime::JsStr;
use crate::runtime::builtins;
use crate::runtime::{Heap, Value};
use std::cmp::Ordering;

#[inline(always)]
pub(crate) fn is_truthy(v: &Value) -> bool {
    builtins::is_truthy(v)
}

#[inline(always)]
pub(crate) fn is_nullish(v: &Value) -> bool {
    matches!(v, Value::Undefined | Value::Null)
}

#[inline(always)]
fn is_object_like(value: &Value) -> bool {
    matches!(
        value,
        Value::Object(_)
            | Value::Array(_)
            | Value::Map(_)
            | Value::Set(_)
            | Value::Date(_)
            | Value::Function(_)
            | Value::DynamicFunction(_)
            | Value::Builtin(_)
            | Value::BoundBuiltin(..)
            | Value::BoundFunction(..)
            | Value::Generator(_)
            | Value::Promise(_)
    )
}

pub(crate) fn loose_eq(a: &Value, b: &Value) -> bool {
    // null and undefined equal each other and nothing else.
    if is_nullish(a) || is_nullish(b) {
        return is_nullish(a) && is_nullish(b);
    }
    match (a, b) {
        (Value::Bool(x), other) | (other, Value::Bool(x)) => {
            let n = if *x { 1.0 } else { 0.0 };
            loose_eq(&Value::Number(n), other)
        }
        (Value::Number(x), Value::Number(y)) => {
            if x.is_nan() || y.is_nan() {
                false
            } else {
                x == y
            }
        }
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Int(x), Value::Number(y)) | (Value::Number(y), Value::Int(x)) => {
            if y.is_nan() {
                false
            } else {
                (*x as f64) == *y
            }
        }
        (Value::Number(x), Value::String(y)) | (Value::String(y), Value::Number(x)) => {
            if x.is_nan() {
                false
            } else {
                let yn = builtins::string_to_number(y);
                *x == yn
            }
        }
        (Value::Int(x), Value::String(y)) | (Value::String(y), Value::Int(x)) => {
            let yn = builtins::string_to_number(y);
            (*x as f64) == yn
        }
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Object(x), Value::Object(y)) => x == y,
        (Value::Undefined, Value::Undefined) | (Value::Null, Value::Null) => true,
        (Value::Symbol(x), Value::Symbol(y)) => x == y,
        (Value::Symbol(_), _) | (_, Value::Symbol(_)) => false,
        (Value::BigInt(x), Value::BigInt(y)) => x == y,
        (Value::BigInt(x), other) | (other, Value::BigInt(x)) => compare_bigint_with(x, other) == Some(Ordering::Equal),
        // Two objects are equal only when they are the same object.
        _ if is_object_like(a) && is_object_like(b) => strict_eq(a, b),
        _ => {
            let na = builtins::to_number(a);
            let nb = builtins::to_number(b);
            if na.is_nan() || nb.is_nan() {
                if matches!(a, Value::Object(_) | Value::Array(_) | Value::Date(_))
                    && matches!(b, Value::Object(_) | Value::Array(_) | Value::Date(_))
                {
                    a == b
                } else {
                    false
                }
            } else {
                na == nb
            }
        }
    }
}

#[inline(always)]
pub(crate) fn strict_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Undefined, Value::Undefined) | (Value::Null, Value::Null) | (Value::Uninit, Value::Uninit) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Int(x), Value::Number(y)) => !y.is_nan() && (*x as f64) == *y,
        (Value::Number(x), Value::Int(y)) => !x.is_nan() && *x == (*y as f64),
        (Value::Number(x), Value::Number(y)) => !x.is_nan() && !y.is_nan() && x == y,
        (Value::BigInt(x), Value::BigInt(y)) => {
            normalize_bigint_decimal(x) == normalize_bigint_decimal(y)
        }
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Symbol(x), Value::Symbol(y)) => x == y,
        (Value::Object(x), Value::Object(y)) => x == y,
        (Value::Array(x), Value::Array(y)) => x == y,
        (Value::Map(x), Value::Map(y)) => x == y,
        (Value::Set(x), Value::Set(y)) => x == y,
        (Value::Date(x), Value::Date(y)) => x == y,
        (Value::Function(x), Value::Function(y)) => x == y,
        (Value::DynamicFunction(x), Value::DynamicFunction(y)) => x == y,
        (Value::Generator(x), Value::Generator(y)) => x == y,
        (Value::Promise(x), Value::Promise(y)) => x == y,
        (Value::Builtin(x), Value::Builtin(y)) => x == y,
        (Value::BoundBuiltin(..), Value::BoundBuiltin(..)) | (Value::BoundFunction(..), Value::BoundFunction(..)) => {
            crate::runtime::builtins::strict_eq(a, b)
        }
        _ => false,
    }
}

fn normalize_bigint_decimal(input: &str) -> (bool, String) {
    let mut digits = input;
    let mut negative = false;
    if let Some(rest) = digits.strip_prefix('-') {
        negative = true;
        digits = rest;
    } else if let Some(rest) = digits.strip_prefix('+') {
        digits = rest;
    }
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        return (false, "0".to_string());
    }
    (negative, digits.to_string())
}

fn compare_bigint_decimal(left: &str, right: &str) -> Ordering {
    let (left_negative, left_digits) = normalize_bigint_decimal(left);
    let (right_negative, right_digits) = normalize_bigint_decimal(right);

    if left_negative != right_negative {
        return if left_negative {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }

    let magnitude_order = left_digits
        .len()
        .cmp(&right_digits.len())
        .then_with(|| left_digits.cmp(&right_digits));

    if left_negative {
        magnitude_order.reverse()
    } else {
        magnitude_order
    }
}

pub(crate) fn value_to_prop_key(v: &Value) -> String {
    value_to_prop_key_impl(v, None)
}

pub(crate) fn value_to_prop_key_with_heap(v: &Value, heap: &crate::runtime::Heap) -> String {
    value_to_prop_key_impl(v, Some(heap))
}

fn value_to_prop_key_impl(v: &Value, heap: Option<&crate::runtime::Heap>) -> String {
    match v {
        Value::String(s) => s.carrier().into_owned(),
        Value::Int(n) => n.to_string(),
        Value::Number(n) => crate::runtime::value::number_to_js_string(*n),
        Value::Bool(b) => b.to_string(),
        Value::BigInt(s) => s.to_string(),
        Value::Null => "null".to_string(),
        Value::Undefined | Value::Uninit => "undefined".to_string(),
        Value::Symbol(id) => heap.map(|h| h.symbol_property_key(*id)).unwrap_or_else(|| format!("Symbol.{}", id)),
        Value::Object(_) | Value::Array(_) | Value::Map(_) | Value::Set(_) | Value::Date(_) => {
            "[object Object]".to_string()
        }
        Value::Function(_)
        | Value::DynamicFunction(_)
        | Value::Builtin(_)
        | Value::BoundBuiltin(_, _, _)
        | Value::BoundFunction(_) => "function".to_string(),
        Value::Generator(_) => "[object Generator]".to_string(),
        Value::Promise(_) | Value::Cell(_) => "[object Promise]".to_string(),
    }
}

#[inline(always)]
pub(crate) fn add_values(a: &Value, b: &Value) -> Value {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => int_add(*x, *y),
        (Value::Number(x), Value::Number(y)) => Value::Number(x + y),
        (Value::Int(x), Value::Number(y)) => Value::Number(*x as f64 + y),
        (Value::Number(x), Value::Int(y)) => Value::Number(x + *y as f64),
        _ => add_other(a, b),
    }
}

#[inline(never)]
fn add_other(a: &Value, b: &Value) -> Value {
    if let Some(v) = bigint_binary("+", a, b) {
        return v;
    }
    match (a, b) {
        (Value::String(x), Value::String(y) | Value::BigInt(y)) => Value::String(x.append(y)),
        (Value::String(x), y) => Value::String(x.append_str(&y.to_string())),
        (Value::BigInt(x), Value::String(y)) => Value::String(x.append(y)),
        (x, Value::String(y)) if y.has_lone() => Value::String(JsStr::from(x.to_string()).append(y)),
        (x, Value::String(y)) => Value::String(JsStr::from(format!("{}{}", x, y))),
        (Value::Object(_), _) | (_, Value::Object(_)) => Value::String(JsStr::from(format!("{a}{b}"))),
        _ => Value::Number(builtins::to_number(a) + builtins::to_number(b)),
    }
}

/// Plain objects, whose conversion to a primitive runs no script, as the text they become.
fn flatten_objects(a: &Value, b: &Value) -> Option<(Value, Value)> {
    if !matches!(a, Value::Object(_)) && !matches!(b, Value::Object(_)) {
        return None;
    }
    let flat = |value: &Value| if matches!(value, Value::Object(_)) { Value::String(JsStr::from(value.to_string())) } else { value.clone() };
    Some((flat(a), flat(b)))
}

#[inline(always)]
pub(crate) fn sub_values(a: &Value, b: &Value) -> Value {
    if let Some(v) = bigint_binary("-", a, b) {
        return v;
    }
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => int_sub(*x, *y),
        (Value::Number(x), Value::Number(y)) => Value::Number(x - y),
        (Value::Int(x), Value::Number(y)) => Value::Number(*x as f64 - y),
        (Value::Number(x), Value::Int(y)) => Value::Number(x - *y as f64),
        _ => Value::Number(builtins::to_number(a) - builtins::to_number(b)),
    }
}

#[inline(always)]
pub(crate) fn mul_values(a: &Value, b: &Value) -> Value {
    if let Some(v) = bigint_binary("*", a, b) {
        return v;
    }
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => int_mul(*x, *y),
        (Value::Number(x), Value::Number(y)) => Value::Number(x * y),
        (Value::Int(x), Value::Number(y)) => Value::Number(*x as f64 * y),
        (Value::Number(x), Value::Int(y)) => Value::Number(x * *y as f64),
        _ => Value::Number(builtins::to_number(a) * builtins::to_number(b)),
    }
}

#[inline(always)]
pub(crate) fn div_values(a: &Value, b: &Value) -> Value {
    if let Some(v) = bigint_binary("/", a, b) {
        return v;
    }
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => {
            if *y == 0 {
                if *x == 0 {
                    Value::Number(f64::NAN)
                } else if *x > 0 {
                    Value::Number(f64::INFINITY)
                } else {
                    Value::Number(f64::NEG_INFINITY)
                }
            } else {
                Value::Number(*x as f64 / *y as f64)
            }
        }
        (Value::Number(x), Value::Number(y)) => Value::Number(x / y),
        (Value::Int(x), Value::Number(y)) => Value::Number(*x as f64 / y),
        (Value::Number(x), Value::Int(y)) => Value::Number(x / *y as f64),
        _ => Value::Number(builtins::to_number(a) / builtins::to_number(b)),
    }
}

#[inline(always)]
pub(crate) fn mod_values(a: &Value, b: &Value) -> Value {
    if let Some(v) = bigint_binary("%", a, b) {
        return v;
    }
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => {
            int_rem(*x, *y)
        }
        (Value::Number(x), Value::Number(y)) => Value::Number(x % y),
        (Value::Int(x), Value::Number(y)) => Value::Number(*x as f64 % y),
        (Value::Number(x), Value::Int(y)) => Value::Number(x % *y as f64),
        _ => Value::Number(builtins::to_number(a) % builtins::to_number(b)),
    }
}

#[inline(always)]
pub(crate) fn pow_values(a: &Value, b: &Value) -> Value {
    if let Some(v) = bigint_binary("**", a, b) {
        return v;
    }
    match (a, b) {
        (Value::Int(x), Value::Int(y)) if *y >= 0 && *y <= 31 => match x.checked_pow(*y as u32) {
            Some(n) => Value::Int(n),
            None => Value::Number(js_pow(f64::from(*x), f64::from(*y))),
        },
        _ => Value::Number(js_pow(builtins::to_number(a), builtins::to_number(b))),
    }
}

/// `**` on numbers: like `powf`, except that ±1 to an infinite power is NaN.
pub(crate) fn js_pow(base: f64, exponent: f64) -> f64 {
    if exponent.is_infinite() && base.abs() == 1.0 || exponent.is_nan() {
        return f64::NAN;
    }
    base.powf(exponent)
}

/// How a BigInt compares with a number or a string, by value; `None` when the other is NaN or
/// not a number in a string.
fn compare_bigint_with(digits: &str, other: &Value) -> Option<Ordering> {
    use crate::runtime::bigint::BigInt;
    let big = BigInt::parse_radix(digits, 10)?;
    let number = match other {
        Value::Int(n) => f64::from(*n),
        Value::Number(n) => *n,
        Value::String(text) => {
            let parsed = builtins::stubs::parse_bigint_text(&text.to_string());
            return Some(big.cmp_value(&parsed?));
        }
        other => builtins::to_number(other),
    };
    if number.is_nan() {
        return None;
    }
    if number.is_infinite() {
        return Some(if number > 0.0 { Ordering::Less } else { Ordering::Greater });
    }
    let whole = number.trunc();
    let order = big.cmp_value(&BigInt::from_f64(whole)?);
    Some(order.then(if number > whole { Ordering::Less } else if number < whole { Ordering::Greater } else { Ordering::Equal }))
}

/// A relational operator on a BigInt and a number or string; `test` takes the order of the left
/// operand to the right one.
fn relate_mixed(a: &Value, b: &Value, test: fn(Ordering) -> bool) -> Option<bool> {
    match (a, b) {
        (Value::BigInt(x), other) => Some(compare_bigint_with(x, other).is_some_and(test)),
        (other, Value::BigInt(y)) => Some(compare_bigint_with(y, other).is_some_and(|order| test(order.reverse()))),
        _ => None,
    }
}

#[inline(always)]
pub(crate) fn lt_values(a: &Value, b: &Value) -> Value {
    let result = match (a, b) {
        (Value::Int(x), Value::Int(y)) => x < y,
        (Value::Number(x), Value::Number(y)) => x < y,
        (Value::Int(x), Value::Number(y)) => (*x as f64) < *y,
        (Value::Number(x), Value::Int(y)) => *x < (*y as f64),
        (Value::BigInt(x), Value::BigInt(y)) => compare_bigint_decimal(x, y).is_lt(),
        (Value::String(x), Value::String(y)) => x < y,
        _ if let Some((x, y)) = flatten_objects(a, b) => return lt_values(&x, &y),
        _ => relate_mixed(a, b, Ordering::is_lt).unwrap_or_else(|| builtins::to_number(a) < builtins::to_number(b)),
    };
    Value::Bool(result)
}

#[inline(always)]
pub(crate) fn lte_values(a: &Value, b: &Value) -> Value {
    let result = match (a, b) {
        (Value::Int(x), Value::Int(y)) => x <= y,
        (Value::Number(x), Value::Number(y)) => x <= y,
        (Value::Int(x), Value::Number(y)) => (*x as f64) <= *y,
        (Value::Number(x), Value::Int(y)) => *x <= (*y as f64),
        (Value::BigInt(x), Value::BigInt(y)) => !compare_bigint_decimal(x, y).is_gt(),
        (Value::String(x), Value::String(y)) => x <= y,
        _ if let Some((x, y)) = flatten_objects(a, b) => return lte_values(&x, &y),
        _ => relate_mixed(a, b, Ordering::is_le).unwrap_or_else(|| builtins::to_number(a) <= builtins::to_number(b)),
    };
    Value::Bool(result)
}

#[inline(always)]
pub(crate) fn gt_values(a: &Value, b: &Value) -> Value {
    let result = match (a, b) {
        (Value::Int(x), Value::Int(y)) => x > y,
        (Value::Number(x), Value::Number(y)) => x > y,
        (Value::Int(x), Value::Number(y)) => (*x as f64) > *y,
        (Value::Number(x), Value::Int(y)) => *x > (*y as f64),
        (Value::BigInt(x), Value::BigInt(y)) => compare_bigint_decimal(x, y).is_gt(),
        (Value::String(x), Value::String(y)) => x > y,
        _ if let Some((x, y)) = flatten_objects(a, b) => return gt_values(&x, &y),
        _ => relate_mixed(a, b, Ordering::is_gt).unwrap_or_else(|| builtins::to_number(a) > builtins::to_number(b)),
    };
    Value::Bool(result)
}

#[inline(always)]
pub(crate) fn gte_values(a: &Value, b: &Value) -> Value {
    let result = match (a, b) {
        (Value::Int(x), Value::Int(y)) => x >= y,
        (Value::Number(x), Value::Number(y)) => x >= y,
        (Value::Int(x), Value::Number(y)) => (*x as f64) >= *y,
        (Value::Number(x), Value::Int(y)) => *x >= (*y as f64),
        (Value::BigInt(x), Value::BigInt(y)) => !compare_bigint_decimal(x, y).is_lt(),
        (Value::String(x), Value::String(y)) => x >= y,
        _ if let Some((x, y)) = flatten_objects(a, b) => return gte_values(&x, &y),
        _ => relate_mixed(a, b, Ordering::is_ge).unwrap_or_else(|| builtins::to_number(a) >= builtins::to_number(b)),
    };
    Value::Bool(result)
}

/// Where the prototype chain of `value` starts.
fn chain_start(value: &Value, heap: &Heap) -> Option<usize> {
    match value {
        Value::Function(index) => match heap.function_object(false, *index) {
            Some(id) => heap.get_proto(id),
            None => heap.maker_prototype(value),
        },
        Value::DynamicFunction(index) => heap.function_parent(*index).or_else(|| if heap.function_object(true, *index).is_none() { heap.maker_prototype(value) } else { None }),
        Value::Object(id) => heap.get_proto(*id),
        _ => heap.exotic_prototype(value).or_else(|| if heap.has_realms() { default_start(value, heap) } else { None }),
    }
}

/// Where the chain starts for a value that no prototype was given to.
#[cold]
fn default_start(value: &Value, heap: &Heap) -> Option<usize> {
    match value {
        Value::Array(id) if heap.is_list(*id) => None,
        Value::Array(_) => heap.array_prototype_id,
        Value::Builtin(_) | Value::BoundBuiltin(..) | Value::BoundFunction(_) => heap.maker_prototype(value),
        _ => heap.plain_home(value),
    }
}

/// Whether the object `prototype` is on the chain of `value`.
pub(crate) enum Chain {
    Found,
    Missing,
    Proxy(usize),
}

/// Walks the prototypes of `value` for `prototype`, stopping at a proxy, whose `getPrototypeOf` may run script.
pub(crate) fn walk_chain(value: &Value, prototype: usize, heap: &Heap) -> Chain {
    let mut current = chain_start(value, heap);
    for _ in 0..=1000 {
        match current {
            Some(id) if id == prototype => return Chain::Found,
            Some(id) if heap.is_proxy_object(id) => return Chain::Proxy(id),
            Some(id) => current = heap.get_proto(id),
            None => return Chain::Missing,
        }
    }
    Chain::Missing
}

pub(crate) fn has_on_chain(value: &Value, prototype: usize, heap: &Heap) -> bool {
    chain_start(value, heap).is_some_and(|start| proto_chain_reaches(start, prototype, heap))
}

#[cold]
pub(crate) fn instanceof_check(value: &Value, constructor: &Value, heap: &Heap) -> bool {
    let constructor = if let Value::BoundFunction(bound) = constructor { &bound.target } else { constructor };
    let start = chain_start(value, heap);
    if let Some(start) = start
        && let Some(target) = constructor_prototype_id(constructor, heap)
        && proto_chain_reaches(start, target, heap)
    {
        return true;
    }
    if matches!(constructor, Value::Function(_) | Value::DynamicFunction(_)) || heap.has_realms() {
        return false;
    }
    let constructor_name = get_constructor_name(constructor, heap);
    match (value, constructor_name.as_deref()) {
        (Value::Array(id), Some("Array")) => !heap.is_list(*id),
        (
            Value::Array(_)
            | Value::Map(_)
            | Value::Set(_)
            | Value::Date(_)
            | Value::Promise(_)
            | Value::Generator(_)
            | Value::Function(_)
            | Value::DynamicFunction(_)
            | Value::Builtin(_)
            | Value::BoundBuiltin(_, _, _)
            | Value::BoundFunction(_),
            Some("Object"),
        ) => true,
        (Value::Map(_), Some("Map")) => true,
        (Value::Set(_), Some("Set")) => true,
        (Value::Date(_), Some("Date")) => true,
        (Value::Promise(_), Some("Promise")) => true,
        (Value::Function(_), Some("Function")) => true,
        (Value::DynamicFunction(_), Some("Function")) => true,
        (Value::Builtin(_), Some("Function")) => true,
        (Value::BoundBuiltin(_, _, _), Some("Function")) => true,
        (Value::BoundFunction(_), Some("Function")) => true,
        (Value::Object(id), Some("Error")) => heap.is_error_object(*id),
        (Value::Object(id), Some("ReferenceError")) => {
            heap.is_error_object(*id)
                && matches!(heap.get_prop(*id, "name"), Value::String(s) if s == "ReferenceError")
        }
        (Value::Object(id), Some("TypeError")) => {
            heap.is_error_object(*id)
                && matches!(heap.get_prop(*id, "name"), Value::String(s) if s == "TypeError")
        }
        (Value::Object(id), Some("RangeError")) => {
            heap.is_error_object(*id)
                && matches!(heap.get_prop(*id, "name"), Value::String(s) if s == "RangeError")
        }
        (Value::Object(id), Some("SyntaxError")) => {
            heap.is_error_object(*id)
                && matches!(heap.get_prop(*id, "name"), Value::String(s) if s == "SyntaxError")
        }
        (Value::Object(id), Some("URIError")) => {
            heap.is_error_object(*id)
                && matches!(heap.get_prop(*id, "name"), Value::String(s) if s == "URIError")
        }
        (Value::Object(id), Some("Object")) => !heap.is_error_object(*id),
        (Value::Object(id), _) => {
            let Some(proto_id) = constructor_prototype_id(constructor, heap) else { return false };
            let mut current = Some(*id);
            let mut depth = 0;
            while let Some(obj_id) = current {
                if depth > 100 {
                    break;
                }
                depth += 1;
                match heap.get_proto(obj_id) {
                    Some(pid) if pid == proto_id => return true,
                    Some(pid) => current = Some(pid),
                    None => break,
                }
            }
            false
        }
        _ => false,
    }
}

/// Whether `constructor` has a `prototype` that is a plain data property holding an object.
pub(crate) fn has_data_prototype(constructor: &Value, heap: &Heap) -> bool {
    constructor_prototype_id(constructor, heap).is_some()
}

/// The `prototype` object of a constructor, when it has one.
fn constructor_prototype_id(constructor: &Value, heap: &Heap) -> Option<usize> {
    let prototype = match constructor {
        Value::Object(cid) => heap.get_prop(*cid, "prototype"),
        Value::Function(fidx) => heap.get_function_prop(*fidx, "prototype"),
        Value::DynamicFunction(didx) => heap.get_dynamic_function_prop(*didx, "prototype"),
        _ => return None,
    };
    match prototype {
        Value::Object(pid) => Some(pid),
        Value::Array(_) => heap.known_chain_object(&prototype),
        _ => None,
    }
}

/// Whether `target` is `start` or one of its prototypes.
fn proto_chain_reaches(start: usize, target: usize, heap: &Heap) -> bool {
    let mut current = Some(start);
    for _ in 0..=100 {
        match current {
            Some(id) if id == target => return true,
            Some(id) => current = heap.get_proto(id),
            None => return false,
        }
    }
    false
}

/// `key in f` for a function value: its own properties, then its prototype
/// chain (a derived class's parent, then `Function.prototype`).
fn function_has_property(function: &Value, key: &str, heap: &Heap) -> bool {
    let own = match function {
        Value::Function(index) => heap.function_has_own_property(*index, key),
        Value::DynamicFunction(index) => heap.dynamic_function_has_own_property(*index, key),
        _ => false,
    };
    if own || matches!(key, "call" | "apply" | "bind" | "name" | "length") {
        return true;
    }
    let holder = heap.property_holder(function);
    holder.is_some_and(|id| heap.object_has_property(id, key))
}

pub(crate) fn in_check(key: &Value, obj: &Value, heap: &Heap) -> Result<bool, String> {
    let key_str = value_to_prop_key_with_heap(key, heap);
    if heap.exotic_has_own(obj, &key_str) {
        return Ok(true);
    }
    match obj {
        Value::Object(id) => Ok(heap.object_has_property(*id, &key_str)),
        Value::Array(id) => Ok(heap.array_has_property(*id, &key_str)),
        Value::Map(_) | Value::Set(_) => Ok(key_str == "size" || !matches!(super::props::resolve_get_prop(obj, &key_str, None, heap), Value::Undefined)),
        Value::Function(_) | Value::DynamicFunction(_) => Ok(function_has_property(obj, &key_str, heap)),

        Value::Builtin(id) => {
            let deletable = key_str == "length" || key_str == "name";
            let has = matches!(
                key_str.as_str(),
                "length" | "name" | "call" | "bind" | "apply"
            );
            Ok(has && (!deletable || !heap.builtin_prop_deleted(*id, &key_str)))
        }
        Value::BoundFunction(bound) => Ok(heap.object_has_property(bound.object, &key_str)),
        Value::BoundBuiltin(_, _, _) => {
            Ok(matches!(key_str.as_str(), "call" | "apply" | "bind" | "name" | "length") || function_has_property(obj, &key_str, heap))
        }
        // Promises and generators are objects with prototype-provided methods.
        Value::Promise(_) | Value::Generator(_) => Ok(!matches!(super::props::resolve_get_prop(obj, &key_str, None, heap), Value::Undefined)),
        Value::Date(_) if !matches!(super::props::resolve_get_prop(obj, &key_str, None, heap), Value::Undefined) => Ok(true),
        Value::Date(_) => Ok(key_str == "length"
            || key_str == "getTime"
            || key_str == "valueOf"
            || key_str == "toString"),
        _ => Err(format!(
            "TypeError: Cannot use 'in' operator to search for '{}' in {}",
            key_str,
            obj.type_name_for_error()
        )),
    }
}

fn get_constructor_name(constructor: &Value, heap: &Heap) -> Option<String> {
    let global = heap.global_object();
    for name in [
        "Array",
        "Object",
        "Error",
        "ReferenceError",
        "TypeError",
        "RangeError",
        "SyntaxError",
        "URIError",
        "Map",
        "Set",
        "Date",
        "Promise",
        "Function",
    ] {
        if heap.get_prop(global, name) == *constructor {
            return Some(name.to_string());
        }
    }
    match constructor {
        Value::Object(id) => {
            if let Value::String(name) = heap.get_prop(*id, "name") {
                return Some(name.into());
            }
            for name in [
                "Array",
                "Object",
                "Error",
                "ReferenceError",
                "TypeError",
                "RangeError",
                "SyntaxError",
                "URIError",
                "Map",
                "Set",
                "Date",
                "Promise",
                "Function",
            ] {
                if let Value::Object(gid) = heap.get_prop(global, name)
                    && gid == *id
                {
                    return Some(name.to_string());
                }
            }
            None
        }
        _ => None,
    }
}

/// The type of a value, as `typeof` names it.
pub(crate) fn type_name(value: &Value, heap: &Heap) -> &'static str {
    match value {
        Value::Undefined | Value::Uninit => "undefined",
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Int(_) | Value::Number(_) => "number",
        Value::BigInt(_) => "bigint",
        Value::String(_) => "string",
        Value::Symbol(_) => "symbol",
        Value::Object(id)
            if heap.host_function_binding(*id).is_some() || heap.object_has_own_property(*id, "__call__") =>
        {
            "function"
        }
        Value::Object(_)
        | Value::Array(_)
        | Value::Map(_)
        | Value::Set(_)
        | Value::Date(_) => "object",
        Value::Function(_)
        | Value::DynamicFunction(_)
        | Value::Builtin(_)
        | Value::BoundBuiltin(_, _, _)
        | Value::BoundFunction(_) => "function",
        Value::Generator(_) | Value::Promise(_) | Value::Cell(_) => "object",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_name_properties_as_text_of_the_number() {
        assert_eq!(value_to_prop_key(&Value::Number(-0.0)), "0");
        assert_eq!(value_to_prop_key(&Value::Number(1e21)), "1e+21");
        assert_eq!(value_to_prop_key(&Value::Number(1e-7)), "1e-7");
    }

    #[test]
    fn a_bigint_compares_with_numbers_and_strings_by_value() {
        let big = |text: &str| Value::BigInt(text.to_string().into());
        assert!(loose_eq(&big("2"), &Value::Int(2)));
        assert!(loose_eq(&Value::Number(2.0), &big("2")));
        assert!(!loose_eq(&big("2"), &Value::Number(2.5)));
        assert!(loose_eq(&big("2"), &Value::String("2".into())));
        assert!(!loose_eq(&big("2"), &Value::Number(f64::NAN)));
        assert_eq!(lt_values(&big("1"), &Value::Int(2)), Value::Bool(true));
        assert_eq!(gt_values(&Value::Number(2.5), &big("2")), Value::Bool(true));
        assert_eq!(lte_values(&big("9007199254740993"), &Value::Number(9007199254740992.0)), Value::Bool(false));
        assert_eq!(lt_values(&big("5"), &Value::Number(f64::INFINITY)), Value::Bool(true));
        assert_eq!(gte_values(&big("5"), &Value::Number(f64::NAN)), Value::Bool(false));
    }

    #[test]
    fn loose_eq_uses_js_style_string_number_coercion() {
        assert!(loose_eq(
            &Value::Int(42),
            &Value::String(JsStr::from(" 42 ".to_string()))
        ));
        assert!(loose_eq(
            &Value::Int(16),
            &Value::String(JsStr::from("0x10".to_string()))
        ));
        assert!(loose_eq(&Value::Int(3), &Value::String(JsStr::from("0b11".to_string()))));
        assert!(loose_eq(&Value::Int(8), &Value::String(JsStr::from("0o10".to_string()))));
        assert!(loose_eq(&Value::Int(0), &Value::String(JsStr::from("".to_string()))));
        assert!(!loose_eq(&Value::Int(1), &Value::String(JsStr::from("0x".to_string()))));
    }

    #[test]
    fn bigint_bitwise_operators_keep_bigint_results() {
        let result = crate::driver::Driver::run(
            "function main() { var a = 12n, b = 10n; return typeof (a & b) === 'bigint' && (a & b) === 8n && (a | b) === 14n && (a ^ b) === 6n && ~a === -13n && (a << 2n) === 48n && (-a >> 1n) === -6n ? 1 : 0; }",
        )
        .expect("run");
        assert_eq!(result, 1);
    }
}

/// Int addition that leaves the int range as a double, as JS numbers do.
#[inline(always)]
pub(crate) fn int_add(a: i32, b: i32) -> Value {
    a.checked_add(b).map(Value::Int).unwrap_or(Value::Number(f64::from(a) + f64::from(b)))
}

#[inline(always)]
pub(crate) fn int_sub(a: i32, b: i32) -> Value {
    a.checked_sub(b).map(Value::Int).unwrap_or(Value::Number(f64::from(a) - f64::from(b)))
}

/// Int multiplication; a zero product with a negative factor is `-0`.
#[inline(always)]
pub(crate) fn int_mul(a: i32, b: i32) -> Value {
    match a.checked_mul(b) {
        Some(0) if a < 0 || b < 0 => Value::Number(-0.0),
        Some(product) => Value::Int(product),
        None => Value::Number(f64::from(a) * f64::from(b)),
    }
}

/// Int remainder: NaN for a zero divisor, `-0` when a negative dividend
/// divides evenly.
#[inline(always)]
pub(crate) fn int_rem(x: i32, y: i32) -> Value {
    match x.checked_rem(y) {
        None if y == 0 => Value::Number(f64::NAN),
        None => Value::Number(-0.0),
        Some(0) if x < 0 => Value::Number(-0.0),
        Some(r) => Value::Int(r),
    }
}

/// A `>>>` result: an int when it fits, else a double.
#[inline(always)]
pub(crate) fn uint32_value(n: u32) -> Value {
    i32::try_from(n).map(Value::Int).unwrap_or(Value::Number(f64::from(n)))
}

/// A numeric, relational or bitwise operator (by opcode) on primitives.
/// Why an operator refuses its operands, both primitives: a Symbol has no number or text, and
/// arithmetic does not mix BigInt with other numbers. One operand of a unary operator comes twice.
pub(crate) fn operand_error(op: u8, a: &Value, b: &Value) -> Option<&'static str> {
    use Value::{BigInt, Int, Number, String, Symbol};
    match (a, b) {
        (Int(_) | Number(_), Int(_) | Number(_)) => None,
        (String(_), String(_)) if op != 0x6e => None,
        (Symbol(_), _) | (_, Symbol(_)) => Some(if op == 0x10 && (matches!(a, String(_)) || matches!(b, String(_))) {
            "Cannot convert a Symbol value to a string"
        } else {
            "Cannot convert a Symbol value to a number"
        }),
        (BigInt(_), BigInt(_)) if op == 0x6e => Some("Cannot convert a BigInt value to a number"),
        (BigInt(_), BigInt(_)) if op == 0x23 => Some("BigInts have no unsigned right shift, use >> instead"),
        (BigInt(_), BigInt(_)) => None,
        (BigInt(_), String(_)) | (String(_), BigInt(_)) if op == 0x10 => None,
        // Comparisons take both kinds.
        (BigInt(_), _) | (_, BigInt(_)) if !matches!(op, 0x14 | 0x19 | 0x1a | 0x1b) => {
            Some("Cannot mix BigInt and other types, use explicit conversions")
        }
        _ => None,
    }
}

/// `ToNumeric` (0x69), `Increment` (0x6a), `Decrement` (0x6b), `Negate` (0x6d) or `UnaryPlus`
/// (0x6e) of a primitive.
pub(crate) fn update_value(op: u8, value: &Value) -> Value {
    if matches!(value, Value::BigInt(_)) {
        let one = Value::BigInt("1".to_string().into());
        return match op {
            0x69 => value.clone(),
            0x6a => add_values(value, &one),
            0x6d => sub_values(&Value::BigInt("0".to_string().into()), value),
            _ => sub_values(value, &one),
        };
    }
    let number = builtins::to_number(value);
    builtins::number_to_value(match op {
        0x69 | 0x6e => number,
        0x6d => -number,
        0x6a => number + 1.0,
        _ => number - 1.0,
    })
}

/// `~` of a primitive.
#[inline(never)]
pub(crate) fn bitwise_not(value: &Value) -> Value {
    match value {
        Value::BigInt(text) => crate::runtime::bigint::BigInt::parse_radix(text, 10).map_or(Value::Int(!value.to_i32()), |big| Value::BigInt(big.not().to_decimal().into())),
        _ => Value::Int(!value.to_i32()),
    }
}

#[inline(never)]
pub(crate) fn primitive_binary(op: u8, a: &Value, b: &Value) -> Value {
    let bigint_op = match op {
        0x24 => Some("&"),
        0x25 => Some("|"),
        0x26 => Some("^"),
        0x1e => Some("<<"),
        0x1f => Some(">>"),
        _ => None,
    };
    if let Some(v) = bigint_op.and_then(|o| bigint_binary(o, a, b)) {
        return v;
    }
    match op {
        0x11 => sub_values(a, b),
        0x12 => mul_values(a, b),
        0x13 => div_values(a, b),
        0x14 => lt_values(a, b),
        0x15 => mod_values(a, b),
        0x16 => pow_values(a, b),
        0x19 => lte_values(a, b),
        0x1a => gt_values(a, b),
        0x1b => gte_values(a, b),
        0x1e => Value::Int(a.to_i32().wrapping_shl((b.to_i32() as u32) & 0x1f)),
        0x1f => Value::Int(a.to_i32().wrapping_shr((b.to_i32() as u32) & 0x1f)),
        0x23 => uint32_value((a.to_i32() as u32).wrapping_shr((b.to_i32() as u32) & 0x1f)),
        0x24 => Value::Int(a.to_i32() & b.to_i32()),
        0x25 => Value::Int(a.to_i32() | b.to_i32()),
        0x26 => Value::Int(a.to_i32() ^ b.to_i32()),
        _ => Value::Undefined,
    }
}

/// Arithmetic on two BigInts (`None` when either operand is not a BigInt).
pub(crate) fn bigint_binary(op: &str, a: &Value, b: &Value) -> Option<Value> {
    use crate::runtime::bigint::BigInt;
    let (Value::BigInt(x), Value::BigInt(y)) = (a, b) else {
        return None;
    };
    let x = BigInt::parse_radix(x, 10)?;
    let y = BigInt::parse_radix(y, 10)?;
    let shift_amount = |n: &BigInt| i64::try_from(n.to_u64_wrapping() as i64).unwrap_or(0);
    let out = match op {
        "+" => x.add(&y),
        "-" => x.sub(&y),
        "*" => x.mul(&y),
        "/" => x.divrem(&y)?.0,
        "%" => x.divrem(&y)?.1,
        "**" => {
            if y.is_negative() {
                return None;
            }
            x.pow(y.to_u64_wrapping())
        }
        "&" => x.and(&y),
        "|" => x.or(&y),
        "^" => x.xor(&y),
        "<<" => x.shift(shift_amount(&y)),
        ">>" => x.shift(-shift_amount(&y)),
        _ => return None,
    };
    Some(Value::BigInt(out.to_decimal().into()))
}
