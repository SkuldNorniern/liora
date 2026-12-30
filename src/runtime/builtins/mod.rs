//! Builtin function dispatch.
//!
//! IDs 0..=MAX_BUILTIN_ID are sequential indices into BUILTINS.
//! See submodules: host, object, array, string, number, boolean, error, math, json, map, set.
use crate::runtime::JsStr;

mod accessor_legacy;
pub(crate) mod agent;
mod array;
mod array_callbacks;
mod array_frozen;
mod array_generic;
mod array_lazy;
mod boolean;
pub(crate) mod collections;
mod compat;
mod date;
pub(crate) use date::PROTOTYPE_METHODS as DATE_PROTOTYPE_METHODS;
mod dollar262;
mod encode;
pub(crate) mod error;
mod eval;
mod for_in;
mod function_ctor;
pub(crate) mod class_members;
mod eval_env;
pub mod arguments_map;
mod function_name;
pub mod private_names;
pub(crate) mod function_proto;
pub(crate) mod generic;
pub(crate) mod generator;
mod group_by;
mod iterator_includes;
mod object_from_entries;
mod host;
mod html_comments;
pub mod internal;
mod instanceof;
pub(crate) mod iterator;
mod iterator_from;
mod iterator_helpers;
mod json;
pub(crate) mod math;
pub mod native_call;
mod number;
mod object;
mod property_descriptor;
pub(crate) mod promise;
pub(crate) mod proxy;
pub(crate) mod proxy_invariants;
mod weakref;
pub mod wasm_native;
mod reflect;
mod set_methods;
mod regexp;
mod regexp_create;
mod regexp_legacy;
pub(crate) use regexp_legacy::{INTERNAL_REGEXP_FLAG, LegacyRegExp};
pub(crate) use object::object_descriptors::assign_length_step;
mod regexp_ops;
mod string;
mod string_args;
mod string_regexp;
pub(crate) mod stubs;
mod symbol;
mod shadow_realm;
mod using;
pub(crate) mod intl;
pub(crate) mod temporal;
mod timeout;
pub(crate) mod typed_array;
mod typed_kernel;

use crate::runtime::{Heap, Value};
use string_args::{Arg, Method};
use std::sync::atomic::{AtomicU64, Ordering};

pub struct BuiltinContext<'a> {
    pub heap: &'a mut Heap,
    /// The program being run, when a builtin is called from it.
    pub program: Option<&'a crate::vm::Program>,
}

#[derive(Debug)]
pub enum BuiltinError {
    Throw(Value),
    Invoke {
        callee: Value,
        this_arg: Value,
        args: Vec<Value>,
        new_object: Option<usize>,
    },
    /// Continue a suspended generator or async function with `sent_value`,
    /// or by throwing it at the suspension point.
    ResumeGenerator {
        gen_id: usize,
        sent_value: Value,
        throwing: bool,
    },
}

#[inline(always)]
fn parse_prefixed_integer(text: &str, radix: u32) -> Option<f64> {
    if text.is_empty() {
        return None;
    }
    let mut number = 0.0f64;
    for digit_char in text.chars() {
        let digit = digit_char.to_digit(radix)? as f64;
        number = number * radix as f64 + digit;
    }
    Some(number)
}

pub fn string_to_number(text: &str) -> f64 {
    let text = text.trim_matches(crate::runtime::regex::is_space);
    if text.is_empty() {
        return 0.0;
    }
    match text {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    if let Some(hex_digits) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        return parse_prefixed_integer(hex_digits, 16).unwrap_or(f64::NAN);
    }
    if let Some(binary_digits) = text.strip_prefix("0b").or_else(|| text.strip_prefix("0B")) {
        return parse_prefixed_integer(binary_digits, 2).unwrap_or(f64::NAN);
    }
    if let Some(octal_digits) = text.strip_prefix("0o").or_else(|| text.strip_prefix("0O")) {
        return parse_prefixed_integer(octal_digits, 8).unwrap_or(f64::NAN);
    }
    if !text.bytes().all(|byte| byte.is_ascii_digit() || matches!(byte, b'+' | b'-' | b'.' | b'e' | b'E')) {
        return f64::NAN;
    }
    text.parse().unwrap_or(f64::NAN)
}

/// Whether the value has `[[Construct]]`. A function of the running program is looked up in
/// `program`; without one it counts as a plain function.
pub fn is_constructor(value: &Value, program: Option<&crate::vm::Program>, heap: &Heap) -> bool {
    let constructs = |chunk: &crate::ir::BytecodeChunk| !(chunk.is_generator || chunk.is_async || chunk.no_construct);
    match value {
        Value::Function(index) => program.and_then(|p| p.chunks.get(*index)).is_none_or(constructs),
        Value::DynamicFunction(index) => heap.dynamic_chunks.get(*index).is_none_or(|chunk| constructs(chunk)),
        // The built-in constructors are objects, apart from these.
        Value::Builtin(id) => matches!(name(*id), "SharedArrayBuffer" | "Proxy"),
        Value::BoundBuiltin(..) => false,
        Value::BoundFunction(bound) => is_constructor(&bound.target, program, heap),
        Value::Object(id) if heap.is_proxy_object(*id) => proxy::is_constructor_proxy(*id, heap),
        Value::Object(id) => is_callable_value(value, heap) && !matches!(heap.get_prop(*id, "__call__"), Value::Builtin(call) if name(call) == "prototypeCall"),
        _ => false,
    }
}

pub fn is_callable_value(value: &Value, heap: &Heap) -> bool {
    match value {
        Value::Function(_)
        | Value::DynamicFunction(_)
        | Value::Builtin(_)
        | Value::BoundBuiltin(_, _, _)
        | Value::BoundFunction(_) => true,
        Value::Object(object_id) => heap.host_function_binding(*object_id).is_some() || matches!(
            heap.get_prop(*object_id, "__call__"),
            Value::Function(_)
                | Value::DynamicFunction(_)
                | Value::Builtin(_)
                | Value::BoundBuiltin(_, _, _)
                | Value::BoundFunction(_)
        ),
        _ => false,
    }
}

pub fn to_length(value: &Value) -> usize {
    const MAX_SAFE_LENGTH: f64 = 9007199254740991.0;
    let number = to_number(value);
    if !number.is_finite() || number <= 0.0 {
        return 0;
    }
    number.floor().min(MAX_SAFE_LENGTH).min(usize::MAX as f64) as usize
}

pub(crate) fn to_number(v: &Value) -> f64 {
    match v {
        Value::Int(n) => *n as f64,
        Value::Number(n) => *n,
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::Null => 0.0,
        Value::Undefined | Value::Uninit => f64::NAN,
        Value::String(s) => string_to_number(s),
        Value::Symbol(_)
        | Value::BigInt(_)
        | Value::Object(_)
        | Value::Array(_)
        | Value::Map(_)
        | Value::Set(_)
        | Value::Date(_)
        | Value::Function(_)
        | Value::DynamicFunction(_)
        | Value::Builtin(_)
        | Value::BoundBuiltin(_, _, _)
        | Value::BoundFunction(_)
        | Value::Generator(_)
        | Value::Promise(_) | Value::Cell(_) => f64::NAN,
    }
}

pub(crate) fn is_truthy(v: &Value) -> bool {
    match v {
        Value::Undefined | Value::Null | Value::Uninit => false,
        Value::Bool(b) => *b,
        Value::Int(n) => *n != 0,
        Value::Number(n) => *n != 0.0 && !n.is_nan(),
        Value::String(s) => !s.is_empty(),
        Value::BigInt(s) => s.as_str() != "0",
        Value::Symbol(_)
        | Value::Object(_)
        | Value::Array(_)
        | Value::Map(_)
        | Value::Set(_)
        | Value::Date(_)
        | Value::Function(_)
        | Value::DynamicFunction(_)
        | Value::Builtin(_)
        | Value::BoundBuiltin(_, _, _)
        | Value::BoundFunction(_)
        | Value::Generator(_)
        | Value::Promise(_) | Value::Cell(_) => true,
    }
}

/// The text of a value as a plain `String`: a lone surrogate in it is U+FFFD.
pub(crate) fn to_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.as_str().to_string(),
        other => to_prop_key(other),
    }
}

/// The name a value gives a property, which keeps lone surrogates apart (see `JsStr::carrier`).
pub(crate) fn to_prop_key(v: &Value) -> String {
    match v {
        Value::String(s) => s.carrier().into_owned(),
        Value::Int(n) => n.to_string(),
        Value::Number(n) => crate::runtime::value::number_to_js_string(*n),
        Value::BigInt(s) => s.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Undefined | Value::Uninit => "undefined".to_string(),
        Value::Symbol(_) => "Symbol()".to_string(),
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

pub(crate) fn to_prop_key_with_heap(v: &Value, heap: &crate::runtime::Heap) -> String {
    match v {
        Value::Symbol(id) => heap.symbol_property_key(*id),
        Value::Object(id) => match heap.wrapped_primitive(*id) {
            Some(Value::Symbol(symbol)) => heap.symbol_property_key(symbol),
            _ => to_prop_key(v),
        },
        _ => to_prop_key(v),
    }
}

pub(crate) fn strict_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Undefined, Value::Undefined) => true,
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Int(x), Value::Number(y)) => !y.is_nan() && (*x as f64) == *y,
        (Value::Number(x), Value::Int(y)) => !x.is_nan() && *x == (*y as f64),
        (Value::Number(x), Value::Number(y)) => !x.is_nan() && !y.is_nan() && x == y,
        (Value::String(x), Value::String(y)) => x == y,
        (Value::BigInt(x), Value::BigInt(y)) => x == y,
        (Value::Symbol(x), Value::Symbol(y)) => x == y,
        (Value::Object(x), Value::Object(y)) => x == y,
        (Value::Array(x), Value::Array(y)) => x == y,
        (Value::Map(x), Value::Map(y)) => x == y,
        (Value::Set(x), Value::Set(y)) => x == y,
        (Value::Date(x), Value::Date(y)) => x == y,
        (Value::Function(x), Value::Function(y)) => x == y,
        (Value::DynamicFunction(x), Value::DynamicFunction(y)) => x == y,
        (Value::Builtin(x), Value::Builtin(y)) => x == y,
        (Value::BoundBuiltin(e, a, b), Value::BoundBuiltin(f, c, d)) => a == c && b == d && e == f,
        (Value::BoundFunction(x), Value::BoundFunction(y)) => x == y,
        (Value::Generator(x), Value::Generator(y)) => x == y,
        (Value::Promise(x), Value::Promise(y)) => x == y,
        _ => false,
    }
}

pub(crate) fn number_to_value(n: f64) -> Value {
    if n.is_finite()
        && n.fract() == 0.0
        && n >= i32::MIN as f64
        && n <= i32::MAX as f64
        && !(n == 0.0 && n.is_sign_negative())
    {
        Value::Int(n as i32)
    } else {
        Value::Number(n)
    }
}

static RNG_STATE: AtomicU64 = AtomicU64::new(0);

pub(crate) fn random_f64() -> f64 {
    let mut state = RNG_STATE.load(Ordering::Relaxed);
    if state == 0 {
        state = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(1);
        if state == 0 {
            state = 1;
        }
    }
    state ^= state << 13;
    state ^= state >> 7;
    state ^= state << 17;
    RNG_STATE.store(state, Ordering::Relaxed);
    (state as f64) / (u64::MAX as f64)
}


pub fn seed_random(seed: u64) {
    RNG_STATE.store(if seed == 0 { 1 } else { seed }, Ordering::Relaxed);
}

pub type BuiltinFn = fn(&[Value], &mut Heap) -> Value;
type ThrowingBuiltinFn = fn(&[Value], &mut BuiltinContext) -> Result<Value, BuiltinError>;

pub trait Builtin {
    fn call(&self, args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError>;
}

enum BuiltinEntry {
    Normal(BuiltinFn),
    Throwing(ThrowingBuiltinFn),
    /// Its arguments are numbers: objects convert first, which may run script.
    Numeric(BuiltinFn),
    /// Its arguments are text: objects convert first, which may run script.
    Textual(BuiltinFn),
    /// The arguments at these positions are integers: objects convert first, which may run script,
    /// and a symbol or BigInt throws; `length_first` skips that for an empty array.
    Positions(BuiltinFn, &'static [usize], bool),
    /// The arguments at these positions are property keys: objects convert first, which may run script.
    Keys(BuiltinFn, &'static [usize]),
    /// A `String` method whose receiver (when `bool`) and arguments convert as `string_args` says.
    Coerced(string_args::Method, &'static [string_args::Arg], bool),
    /// A `Date` method: the receiver must be a date.
    Date(BuiltinFn),
    /// A `Date` setter: the time value is read before its arguments convert to numbers.
    DateSetter(&'static date::Setter),
}

impl Builtin for BuiltinEntry {
    fn call(&self, args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
        match self {
            Self::Normal(f) => Ok(f(args, ctx.heap)),
            Self::Throwing(f) => f(args, ctx),
            Self::Numeric(f) => native_call::with_primitives_if_needed(args, native_call::Hint::Number, *f, ctx.heap),
            Self::Textual(f) => native_call::with_primitives_if_needed(args, native_call::Hint::String, *f, ctx.heap),
            Self::Keys(f, positions) => native_call::with_keys_at(args, positions, *f, ctx.heap),
            Self::Coerced(method, kinds, this) => string_args::call(*method, kinds, *this, args, ctx),
            Self::Date(f) => date::call(*f, args, ctx),
            Self::DateSetter(setter) => date::call_setter(setter, args, ctx),
            Self::Positions(f, positions, length_first) => native_call::with_numbers_at(args, positions, *length_first, *f, ctx.heap),
        }
    }
}

pub struct BuiltinDef {
    pub category: &'static str,
    pub name: &'static str,
    entry: BuiltinEntry,
}

const BUILTINS: &[BuiltinDef] = &[
    // Host
    BuiltinDef {
        category: "Host",
        name: "print",
        entry: BuiltinEntry::Normal(host::print),
    },
    // Array 0..11
    BuiltinDef {
        category: "Array",
        name: "push",
        entry: BuiltinEntry::Normal(array::push),
    },
    BuiltinDef {
        category: "Array",
        name: "pop",
        entry: BuiltinEntry::Normal(array::pop),
    },
    BuiltinDef {
        category: "Array",
        name: "isArray",
        entry: BuiltinEntry::Throwing(array::is_array_checked),
    },
    BuiltinDef {
        category: "Array",
        name: "slice",
        entry: BuiltinEntry::Positions(array::slice_keeping_subclass, &[1, 2], false),
    },
    BuiltinDef {
        category: "Array",
        name: "concat",
        entry: BuiltinEntry::Normal(array::concat_keeping_subclass),
    },
    BuiltinDef {
        category: "Array",
        name: "indexOf",
        entry: BuiltinEntry::Positions(array::index_of, &[2], true),
    },
    BuiltinDef {
        category: "Array",
        name: "join",
        entry: BuiltinEntry::Normal(array::join),
    },
    BuiltinDef {
        category: "Array",
        name: "shift",
        entry: BuiltinEntry::Normal(array::shift),
    },
    BuiltinDef {
        category: "Array",
        name: "unshift",
        entry: BuiltinEntry::Normal(array::unshift),
    },
    BuiltinDef {
        category: "Array",
        name: "reverse",
        entry: BuiltinEntry::Normal(array::reverse),
    },
    BuiltinDef {
        category: "Array",
        name: "includes",
        entry: BuiltinEntry::Positions(array::includes, &[2], true),
    },
    BuiltinDef {
        category: "Array",
        name: "at",
        entry: BuiltinEntry::Positions(array::at, &[1], false),
    },
    BuiltinDef {
        category: "Array",
        name: "fill",
        entry: BuiltinEntry::Positions(array::fill, &[2, 3], false),
    },
    BuiltinDef {
        category: "Array",
        name: "lastIndexOf",
        entry: BuiltinEntry::Positions(array::last_index_of, &[2], true),
    },
    BuiltinDef {
        category: "Array",
        name: "toString",
        entry: BuiltinEntry::Normal(array::to_string),
    },
    BuiltinDef {
        category: "Array",
        name: "map",
        entry: BuiltinEntry::Throwing(array_callbacks::map),
    },
    BuiltinDef {
        category: "Array",
        name: "reduce",
        entry: BuiltinEntry::Throwing(array_callbacks::reduce),
    },
    BuiltinDef {
        category: "Array",
        name: "reduceRight",
        entry: BuiltinEntry::Throwing(array_callbacks::reduce_right),
    },
    BuiltinDef {
        category: "Array",
        name: "some",
        entry: BuiltinEntry::Throwing(array_callbacks::some),
    },
    BuiltinDef {
        category: "Array",
        name: "every",
        entry: BuiltinEntry::Throwing(array_callbacks::every),
    },
    BuiltinDef {
        category: "Array",
        name: "forEach",
        entry: BuiltinEntry::Throwing(array_callbacks::for_each),
    },
    BuiltinDef {
        category: "Array",
        name: "filter",
        entry: BuiltinEntry::Throwing(array_callbacks::filter),
    },
    BuiltinDef {
        category: "Array",
        name: "splice",
        entry: BuiltinEntry::Positions(array::splice, &[1, 2], false),
    },
    BuiltinDef {
        category: "Array",
        name: "sort",
        entry: BuiltinEntry::Throwing(array_callbacks::sort),
    },
    BuiltinDef {
        category: "Array",
        name: "toLocaleString",
        entry: BuiltinEntry::Normal(array::to_locale_string),
    },
    BuiltinDef {
        category: "Array",
        name: "values",
        entry: BuiltinEntry::Throwing(iterator::array_values),
    },
    BuiltinDef {
        category: "Array",
        name: "keys",
        entry: BuiltinEntry::Throwing(iterator::array_keys),
    },
    BuiltinDef {
        category: "Array",
        name: "entries",
        entry: BuiltinEntry::Throwing(iterator::array_entries),
    },
    BuiltinDef {
        category: "Array",
        name: "find",
        entry: BuiltinEntry::Throwing(array_callbacks::find),
    },
    BuiltinDef {
        category: "Array",
        name: "findIndex",
        entry: BuiltinEntry::Throwing(array_callbacks::find_index),
    },
    BuiltinDef {
        category: "Array",
        name: "findLast",
        entry: BuiltinEntry::Throwing(array_callbacks::find_last),
    },
    BuiltinDef {
        category: "Array",
        name: "findLastIndex",
        entry: BuiltinEntry::Throwing(array_callbacks::find_last_index),
    },
    BuiltinDef {
        category: "Array",
        name: "flat",
        entry: BuiltinEntry::Positions(array::flat, &[1], false),
    },
    BuiltinDef {
        category: "Array",
        name: "flatMap",
        entry: BuiltinEntry::Throwing(array_callbacks::flat_map),
    },
    BuiltinDef {
        category: "Array",
        name: "copyWithin",
        entry: BuiltinEntry::Positions(array::copy_within, &[1, 2, 3], false),
    },
    BuiltinDef {
        category: "Array",
        name: "toReversed",
        entry: BuiltinEntry::Normal(array::to_reversed),
    },
    BuiltinDef {
        category: "Array",
        name: "toSorted",
        entry: BuiltinEntry::Throwing(array_callbacks::to_sorted),
    },
    BuiltinDef {
        category: "Array",
        name: "toSpliced",
        entry: BuiltinEntry::Positions(array::to_spliced, &[1, 2], false),
    },
    BuiltinDef {
        category: "Array",
        name: "with",
        entry: BuiltinEntry::Positions(array::array_with, &[1], false),
    },
    BuiltinDef {
        category: "Array",
        name: "from",
        entry: BuiltinEntry::Throwing(array_callbacks::from),
    },
    BuiltinDef {
        category: "Array",
        name: "of",
        entry: BuiltinEntry::Normal(array::array_of),
    },
    BuiltinDef {
        category: "Array",
        name: "create",
        entry: BuiltinEntry::Throwing(array::array_create_checked),
    },
    // Math 0..8
    BuiltinDef {
        category: "Math",
        name: "floor",
        entry: BuiltinEntry::Numeric(math::floor),
    },
    BuiltinDef {
        category: "Math",
        name: "abs",
        entry: BuiltinEntry::Numeric(math::abs),
    },
    BuiltinDef {
        category: "Math",
        name: "min",
        entry: BuiltinEntry::Numeric(math::min),
    },
    BuiltinDef {
        category: "Math",
        name: "max",
        entry: BuiltinEntry::Numeric(math::max),
    },
    BuiltinDef {
        category: "Math",
        name: "pow",
        entry: BuiltinEntry::Numeric(math::pow),
    },
    BuiltinDef {
        category: "Math",
        name: "ceil",
        entry: BuiltinEntry::Numeric(math::ceil),
    },
    BuiltinDef {
        category: "Math",
        name: "round",
        entry: BuiltinEntry::Numeric(math::round),
    },
    BuiltinDef {
        category: "Math",
        name: "sqrt",
        entry: BuiltinEntry::Numeric(math::sqrt),
    },
    BuiltinDef {
        category: "Math",
        name: "random",
        entry: BuiltinEntry::Normal(math::random),
    },
    BuiltinDef {
        category: "Math",
        name: "sign",
        entry: BuiltinEntry::Numeric(math::sign),
    },
    BuiltinDef {
        category: "Math",
        name: "trunc",
        entry: BuiltinEntry::Numeric(math::trunc),
    },
    BuiltinDef {
        category: "Math",
        name: "sumPrecise",
        entry: BuiltinEntry::Throwing(math::sum_precise),
    },
    BuiltinDef { category: "Math", name: "sin", entry: BuiltinEntry::Numeric(math::sin) },
    BuiltinDef { category: "Math", name: "cos", entry: BuiltinEntry::Numeric(math::cos) },
    BuiltinDef { category: "Math", name: "tan", entry: BuiltinEntry::Numeric(math::tan) },
    BuiltinDef { category: "Math", name: "asin", entry: BuiltinEntry::Numeric(math::asin) },
    BuiltinDef { category: "Math", name: "acos", entry: BuiltinEntry::Numeric(math::acos) },
    BuiltinDef { category: "Math", name: "atan", entry: BuiltinEntry::Numeric(math::atan) },
    BuiltinDef { category: "Math", name: "atan2", entry: BuiltinEntry::Numeric(math::atan2) },
    BuiltinDef { category: "Math", name: "sinh", entry: BuiltinEntry::Numeric(math::sinh) },
    BuiltinDef { category: "Math", name: "cosh", entry: BuiltinEntry::Numeric(math::cosh) },
    BuiltinDef { category: "Math", name: "tanh", entry: BuiltinEntry::Numeric(math::tanh) },
    BuiltinDef { category: "Math", name: "asinh", entry: BuiltinEntry::Numeric(math::asinh) },
    BuiltinDef { category: "Math", name: "acosh", entry: BuiltinEntry::Numeric(math::acosh) },
    BuiltinDef { category: "Math", name: "atanh", entry: BuiltinEntry::Numeric(math::atanh) },
    BuiltinDef { category: "Math", name: "exp", entry: BuiltinEntry::Numeric(math::exp) },
    BuiltinDef { category: "Math", name: "expm1", entry: BuiltinEntry::Numeric(math::expm1) },
    BuiltinDef { category: "Math", name: "log", entry: BuiltinEntry::Numeric(math::log) },
    BuiltinDef { category: "Math", name: "log1p", entry: BuiltinEntry::Numeric(math::log1p) },
    BuiltinDef { category: "Math", name: "log10", entry: BuiltinEntry::Numeric(math::log10) },
    BuiltinDef { category: "Math", name: "log2", entry: BuiltinEntry::Numeric(math::log2) },
    BuiltinDef { category: "Math", name: "cbrt", entry: BuiltinEntry::Numeric(math::cbrt) },
    BuiltinDef { category: "Math", name: "hypot", entry: BuiltinEntry::Numeric(math::hypot) },
    BuiltinDef { category: "Math", name: "clz32", entry: BuiltinEntry::Numeric(math::clz32) },
    BuiltinDef { category: "Math", name: "imul", entry: BuiltinEntry::Numeric(math::imul) },
    BuiltinDef { category: "Math", name: "fround", entry: BuiltinEntry::Numeric(math::fround) },
    BuiltinDef { category: "Math", name: "f16round", entry: BuiltinEntry::Numeric(math::f16round) },
    // Json 0..1
    BuiltinDef {
        category: "Json",
        name: "parse",
        entry: BuiltinEntry::Coerced(Method::Throwing(json::parse), &[Arg::Text], false),
    },
    BuiltinDef {
        category: "Json",
        name: "rawJSON",
        entry: BuiltinEntry::Coerced(Method::Throwing(json::raw_json), &[Arg::Text], false),
    },
    BuiltinDef {
        category: "Json",
        name: "isRawJSON",
        entry: BuiltinEntry::Throwing(json::is_raw_json),
    },
    BuiltinDef {
        category: "Json",
        name: "wrapperKind",
        entry: BuiltinEntry::Normal(json::wrapper_kind),
    },
    BuiltinDef {
        category: "Json",
        name: "stringify",
        entry: BuiltinEntry::Throwing(json::stringify),
    },
    // Object 0..7
    BuiltinDef {
        category: "Arguments",
        name: "throwTypeError",
        entry: BuiltinEntry::Throwing(object::throw_type_error),
    },
    BuiltinDef {
        category: "Object",
        name: "create",
        entry: BuiltinEntry::Throwing(object::create_checked),
    },
    BuiltinDef {
        category: "Object",
        name: "toObject",
        entry: BuiltinEntry::Normal(object::to_object),
    },
    BuiltinDef {
        category: "Object",
        name: "keys",
        entry: BuiltinEntry::Throwing(proxy::object_keys),
    },
    BuiltinDef {
        category: "Object",
        name: "values",
        entry: BuiltinEntry::Throwing(object::values),
    },
    BuiltinDef {
        category: "Object",
        name: "entries",
        entry: BuiltinEntry::Throwing(object::entries),
    },
    BuiltinDef {
        category: "Object",
        name: "assign",
        entry: BuiltinEntry::Throwing(object::assign),
    },
    BuiltinDef {
        category: "Object",
        name: "copyData",
        entry: BuiltinEntry::Throwing(object::copy_data),
    },
    BuiltinDef {
        category: "Object",
        name: "hasOwnProperty",
        entry: BuiltinEntry::Keys(object::has_own_property, &[1]),
    },
    BuiltinDef {
        category: "Object",
        name: "preventExtensions",
        entry: BuiltinEntry::Throwing(proxy::object_prevent_extensions),
    },
    BuiltinDef {
        category: "Object",
        name: "seal",
        entry: BuiltinEntry::Throwing(object::seal_checked),
    },
    BuiltinDef {
        category: "Object",
        name: "setPrototypeOf",
        entry: BuiltinEntry::Throwing(proxy::object_set_prototype_of),
    },
    BuiltinDef {
        category: "Object",
        name: "propertyIsEnumerable",
        entry: BuiltinEntry::Keys(object::property_is_enumerable, &[1]),
    },
    BuiltinDef {
        category: "Object",
        name: "protoGet",
        entry: BuiltinEntry::Normal(object::proto_get),
    },
    BuiltinDef {
        category: "Object",
        name: "protoSet",
        entry: BuiltinEntry::Throwing(object::proto_set),
    },
    BuiltinDef {
        category: "Object",
        name: "getPrototypeOf",
        entry: BuiltinEntry::Throwing(proxy::object_get_prototype_of),
    },
    BuiltinDef {
        category: "Object",
        name: "freeze",
        entry: BuiltinEntry::Throwing(object::freeze_checked),
    },
    BuiltinDef {
        category: "Object",
        name: "valueOf",
        entry: BuiltinEntry::Normal(object::value_of),
    },
    BuiltinDef {
        category: "Object",
        name: "isPrototypeOf",
        entry: BuiltinEntry::Throwing(object::is_prototype_of_op),
    },
    BuiltinDef {
        category: "Object",
        name: "__defineGetter__",
        entry: BuiltinEntry::Throwing(accessor_legacy::define_getter),
    },
    BuiltinDef {
        category: "Object",
        name: "__defineSetter__",
        entry: BuiltinEntry::Throwing(accessor_legacy::define_setter),
    },
    BuiltinDef {
        category: "Object",
        name: "__lookupGetter__",
        entry: BuiltinEntry::Throwing(accessor_legacy::lookup_getter),
    },
    BuiltinDef {
        category: "Object",
        name: "__lookupSetter__",
        entry: BuiltinEntry::Throwing(accessor_legacy::lookup_setter),
    },
    BuiltinDef { category: "Object", name: "setFunctionName", entry: BuiltinEntry::Throwing(function_name::set_function_name) },
    BuiltinDef { category: "Eval", name: "newEnv", entry: BuiltinEntry::Normal(eval_env::new_env) },
    BuiltinDef { category: "Class", name: "method", entry: BuiltinEntry::Throwing(class_members::method) },
    BuiltinDef { category: "Class", name: "accessor", entry: BuiltinEntry::Throwing(class_members::accessor) },
    BuiltinDef { category: "Class", name: "derivedReturn", entry: BuiltinEntry::Throwing(class_members::derived_return) },
    BuiltinDef { category: "Class", name: "superConstructor", entry: BuiltinEntry::Throwing(class_members::super_constructor) },
    BuiltinDef { category: "Class", name: "requireConstructor", entry: BuiltinEntry::Throwing(class_members::require_constructor) },
    BuiltinDef { category: "Class", name: "requireStore", entry: BuiltinEntry::Throwing(class_members::require_store) },
    BuiltinDef { category: "Class", name: "bindSuper", entry: BuiltinEntry::Throwing(class_members::bind_super) },
    BuiltinDef { category: "Class", name: "heritageSource", entry: BuiltinEntry::Throwing(class_members::heritage_source) },
    BuiltinDef { category: "Class", name: "link", entry: BuiltinEntry::Throwing(class_members::link) },
    BuiltinDef { category: "Arguments", name: "mappedGet", entry: BuiltinEntry::Normal(arguments_map::mapped_get) },
    BuiltinDef { category: "Private", name: "newName", entry: BuiltinEntry::Throwing(private_names::new_name) },
    BuiltinDef { category: "Private", name: "get", entry: BuiltinEntry::Throwing(private_names::get) },
    BuiltinDef { category: "Private", name: "set", entry: BuiltinEntry::Throwing(private_names::set) },
    BuiltinDef { category: "Private", name: "has", entry: BuiltinEntry::Throwing(private_names::has) },
    BuiltinDef { category: "Private", name: "addField", entry: BuiltinEntry::Throwing(private_names::add_field) },
    BuiltinDef { category: "Private", name: "addMethod", entry: BuiltinEntry::Throwing(private_names::add_method) },
    BuiltinDef { category: "Object", name: "toLocaleString", entry: BuiltinEntry::Throwing(object::to_locale_string) },
    BuiltinDef { category: "Object", name: "classHeritage", entry: BuiltinEntry::Throwing(object::class_heritage) },
    BuiltinDef { category: "Object", name: "staticMemberKey", entry: BuiltinEntry::Throwing(object::static_member_key) },
    BuiltinDef {
        category: "Object",
        name: "hideMethods",
        entry: BuiltinEntry::Normal(object::hide_methods),
    },
    BuiltinDef {
        category: "Object",
        name: "isExtensible",
        entry: BuiltinEntry::Throwing(proxy::object_is_extensible),
    },
    BuiltinDef {
        category: "Object",
        name: "isFrozen",
        entry: BuiltinEntry::Normal(object::is_frozen),
    },
    BuiltinDef {
        category: "Object",
        name: "isSealed",
        entry: BuiltinEntry::Normal(object::is_sealed),
    },
    BuiltinDef {
        category: "Object",
        name: "hasOwn",
        entry: BuiltinEntry::Keys(object::has_own, &[1]),
    },
    BuiltinDef {
        category: "Object",
        name: "is",
        entry: BuiltinEntry::Normal(object::is_same_value),
    },
    BuiltinDef {
        category: "Object",
        name: "fromEntries",
        entry: BuiltinEntry::Throwing(object_from_entries::from_entries),
    },
    BuiltinDef {
        category: "Object",
        name: "requireObjectCoercible",
        entry: BuiltinEntry::Throwing(object::require_object_coercible),
    },
    // Type 0..3 (String, Error, Number, Boolean constructors)
    BuiltinDef {
        category: "Type",
        name: "String",
        entry: BuiltinEntry::Throwing(string::string_convert),
    },
    BuiltinDef {
        category: "Type",
        name: "Error",
        entry: BuiltinEntry::Throwing(error::error_checked),
    },
    BuiltinDef { category: "Error", name: "AggregateError", entry: BuiltinEntry::Throwing(error::aggregate_error) },
    BuiltinDef {
        category: "Error",
        name: "captureStackTrace",
        entry: BuiltinEntry::Normal(error::capture_stack_trace),
    },
    BuiltinDef {
        category: "Type",
        name: "Number",
        entry: BuiltinEntry::Throwing(number::number_converting),
    },
    BuiltinDef {
        category: "Type",
        name: "Boolean",
        entry: BuiltinEntry::Normal(boolean::boolean),
    },
    BuiltinDef {
        category: "Number",
        name: "isInteger",
        entry: BuiltinEntry::Normal(number::is_integer),
    },
    BuiltinDef {
        category: "Number",
        name: "isSafeInteger",
        entry: BuiltinEntry::Normal(number::is_safe_integer),
    },
    BuiltinDef {
        category: "Number",
        name: "isFinite",
        entry: BuiltinEntry::Normal(number::number_is_finite),
    },
    BuiltinDef {
        category: "Number",
        name: "isNaN",
        entry: BuiltinEntry::Normal(number::number_is_nan),
    },
    BuiltinDef {
        category: "Number",
        name: "primitiveToString",
        entry: BuiltinEntry::Throwing(number::primitive_to_string_converting),
    },
    BuiltinDef {
        category: "Number",
        name: "primitiveValueOf",
        entry: BuiltinEntry::Throwing(number::primitive_value_of),
    },
    BuiltinDef { category: "Number", name: "toFixed", entry: BuiltinEntry::Throwing(number::to_fixed_converting) },
    BuiltinDef { category: "Number", name: "toPrecision", entry: BuiltinEntry::Throwing(number::to_precision_converting) },
    BuiltinDef { category: "Number", name: "toExponential", entry: BuiltinEntry::Throwing(number::to_exponential_converting) },
    BuiltinDef { category: "Number", name: "toLocaleString", entry: BuiltinEntry::Throwing(number::to_locale_string) },
    // String 0..6 (methods)
    BuiltinDef {
        category: "String",
        name: "symbol_iterator",
        entry: BuiltinEntry::Coerced(Method::Throwing(string::symbol_iterator), &[], true),
    },
    BuiltinDef {
        category: "String",
        name: "split",
        entry: BuiltinEntry::Throwing(string_regexp::split),
    },
    BuiltinDef {
        category: "String",
        name: "match",
        entry: BuiltinEntry::Throwing(string_regexp::match_),
    },
    BuiltinDef {
        category: "String",
        name: "matchAll",
        entry: BuiltinEntry::Throwing(string_regexp::match_all),
    },
    BuiltinDef {
        category: "String",
        name: "search",
        entry: BuiltinEntry::Throwing(string_regexp::search),
    },
    BuiltinDef {
        category: "String",
        name: "replace",
        entry: BuiltinEntry::Throwing(string_regexp::replace),
    },
    BuiltinDef {
        category: "String",
        name: "replaceAll",
        entry: BuiltinEntry::Throwing(string_regexp::replace_all),
    },
    BuiltinDef {
        category: "String",
        name: "includes",
        entry: BuiltinEntry::Coerced(Method::Plain(string::includes), &[Arg::Pattern, Arg::Integer], true),
    },
    BuiltinDef {
        category: "String",
        name: "padStart",
        entry: BuiltinEntry::Coerced(Method::Plain(string::pad_start), &[Arg::Length, Arg::Text], true),
    },
    BuiltinDef {
        category: "String",
        name: "padEnd",
        entry: BuiltinEntry::Coerced(Method::Plain(string::pad_end), &[Arg::Length, Arg::Text], true),
    },
    BuiltinDef {
        category: "String",
        name: "trim",
        entry: BuiltinEntry::Coerced(Method::Plain(string::trim), &[], true),
    },
    BuiltinDef {
        category: "String",
        name: "startsWith",
        entry: BuiltinEntry::Coerced(Method::Plain(string::starts_with), &[Arg::Pattern, Arg::Integer], true),
    },
    BuiltinDef {
        category: "String",
        name: "endsWith",
        entry: BuiltinEntry::Coerced(Method::Plain(string::ends_with), &[Arg::Pattern, Arg::Integer], true),
    },
    BuiltinDef {
        category: "String",
        name: "toLowerCase",
        entry: BuiltinEntry::Coerced(Method::Plain(string::to_lower_case), &[], true),
    },
    BuiltinDef {
        category: "String",
        name: "toUpperCase",
        entry: BuiltinEntry::Coerced(Method::Plain(string::to_upper_case), &[], true),
    },
    BuiltinDef {
        category: "String",
        name: "toLocaleLowerCase",
        entry: BuiltinEntry::Coerced(Method::Plain(string::to_lower_case), &[], true),
    },
    BuiltinDef {
        category: "String",
        name: "toLocaleUpperCase",
        entry: BuiltinEntry::Coerced(Method::Plain(string::to_upper_case), &[], true),
    },
    BuiltinDef {
        category: "String",
        name: "charAt",
        entry: BuiltinEntry::Coerced(Method::Plain(string::char_at), &[Arg::Integer], true),
    },
    BuiltinDef {
        category: "String",
        name: "charCodeAt",
        entry: BuiltinEntry::Coerced(Method::Plain(string::char_code_at), &[Arg::Integer], true),
    },
    BuiltinDef {
        category: "String",
        name: "codePointAt",
        entry: BuiltinEntry::Coerced(Method::Plain(string::code_point_at), &[Arg::Integer], true),
    },
    BuiltinDef {
        category: "String",
        name: "at",
        entry: BuiltinEntry::Coerced(Method::Plain(string::at), &[Arg::Integer], true),
    },
    BuiltinDef {
        category: "String",
        name: "repeat",
        entry: BuiltinEntry::Coerced(Method::Throwing(string::repeat), &[Arg::Integer], true),
    },
    BuiltinDef {
        category: "String",
        name: "fromCharCode",
        entry: BuiltinEntry::Coerced(Method::Plain(string::from_char_code), &[Arg::NumberRest], false),
    },
    BuiltinDef {
        category: "String",
        name: "anchor",
        entry: BuiltinEntry::Coerced(Method::Plain(string::anchor), &[Arg::Text], true),
    },
    BuiltinDef {
        category: "String",
        name: "big",
        entry: BuiltinEntry::Coerced(Method::Plain(string::big), &[], true),
    },
    BuiltinDef {
        category: "String",
        name: "blink",
        entry: BuiltinEntry::Coerced(Method::Plain(string::blink), &[], true),
    },
    BuiltinDef {
        category: "String",
        name: "bold",
        entry: BuiltinEntry::Coerced(Method::Plain(string::bold), &[], true),
    },
    BuiltinDef {
        category: "String",
        name: "fixed",
        entry: BuiltinEntry::Coerced(Method::Plain(string::fixed), &[], true),
    },
    BuiltinDef {
        category: "String",
        name: "fontcolor",
        entry: BuiltinEntry::Coerced(Method::Plain(string::fontcolor), &[Arg::Text], true),
    },
    BuiltinDef {
        category: "String",
        name: "fontsize",
        entry: BuiltinEntry::Coerced(Method::Plain(string::fontsize), &[Arg::Text], true),
    },
    BuiltinDef {
        category: "String",
        name: "italics",
        entry: BuiltinEntry::Coerced(Method::Plain(string::italics), &[], true),
    },
    BuiltinDef {
        category: "String",
        name: "link",
        entry: BuiltinEntry::Coerced(Method::Plain(string::link), &[Arg::Text], true),
    },
    // Error 0 (isError)
    BuiltinDef {
        category: "Error",
        name: "isError",
        entry: BuiltinEntry::Normal(error::is_error),
    },
    // RegExp 0..2
    BuiltinDef {
        category: "RegExp",
        name: "escape",
        entry: BuiltinEntry::Throwing(regexp::escape),
    },
    BuiltinDef {
        category: "RegExp",
        name: "create",
        entry: BuiltinEntry::Throwing(regexp::create),
    },
    BuiltinDef {
        category: "RegExp",
        name: "construct",
        entry: BuiltinEntry::Throwing(regexp::construct),
    },
    BuiltinDef {
        category: "RegExp",
        name: "exec",
        entry: BuiltinEntry::Coerced(Method::Throwing(regexp_ops::exec), &[Arg::Regexp, Arg::Text, Arg::LastIndex], false),
    },
    BuiltinDef {
        category: "RegExp",
        name: "test",
        entry: BuiltinEntry::Coerced(Method::Throwing(regexp_ops::test), &[Arg::Object, Arg::Text, Arg::LastIndex], false),
    },
    BuiltinDef {
        category: "RegExp",
        name: "compile",
        entry: BuiltinEntry::Throwing(regexp::compile),
    },
    BuiltinDef {
        category: "RegExp",
        name: "symbol_match",
        entry: BuiltinEntry::Coerced(Method::Throwing(regexp::symbol_match), &[Arg::Object, Arg::Text], false),
    },
    BuiltinDef { category: "RegExp", name: "symbol_matchAll", entry: BuiltinEntry::Coerced(Method::Throwing(regexp::symbol_match_all), &[Arg::Object, Arg::Text], false) },
    BuiltinDef { category: "Date", name: "toPrimitive", entry: BuiltinEntry::Throwing(native_call::date_to_primitive) },
    BuiltinDef { category: "Iterator", name: "getAsyncIterator", entry: BuiltinEntry::Throwing(iterator::get_async_iterator) },
    BuiltinDef { category: "Iterator", name: "getAsyncDelegate", entry: BuiltinEntry::Throwing(iterator::get_async_delegate) },
    BuiltinDef { category: "Date", name: "zoneName", entry: BuiltinEntry::Normal(date::zone_name) },
    BuiltinDef { category: "Date", name: "zoneOffset", entry: BuiltinEntry::Normal(date::zone_offset) },
    BuiltinDef { category: "Temporal", name: "info", entry: BuiltinEntry::Normal(temporal::locale::info) },
    BuiltinDef { category: "Temporal", name: "offset", entry: BuiltinEntry::Normal(temporal::locale::offset) },
    BuiltinDef { category: "Temporal", name: "fields", entry: BuiltinEntry::Normal(temporal::locale::fields) },
    BuiltinDef { category: "Temporal", name: "zoneId", entry: BuiltinEntry::Normal(temporal::locale::zone_id) },
    BuiltinDef { category: "Intl", name: "canon", entry: BuiltinEntry::Normal(intl::canon) },
    BuiltinDef { category: "Intl", name: "make", entry: BuiltinEntry::Normal(intl::make) },
    BuiltinDef { category: "Intl", name: "part", entry: BuiltinEntry::Normal(intl::part) },
    BuiltinDef { category: "Intl", name: "maximize", entry: BuiltinEntry::Normal(intl::maximize) },
    BuiltinDef { category: "Intl", name: "minimize", entry: BuiltinEntry::Normal(intl::minimize) },
    BuiltinDef { category: "Intl", name: "info", entry: BuiltinEntry::Normal(intl::info) },
    BuiltinDef { category: "Intl", name: "values", entry: BuiltinEntry::Normal(intl::values) },
    BuiltinDef { category: "Intl", name: "nf", entry: BuiltinEntry::Normal(intl::number_parts) },
    BuiltinDef { category: "Intl", name: "nfs", entry: BuiltinEntry::Normal(intl::number_text) },
    BuiltinDef { category: "Intl", name: "nfr", entry: BuiltinEntry::Normal(intl::number_range) },
    BuiltinDef { category: "Intl", name: "pluralSelect", entry: BuiltinEntry::Normal(intl::plural_select) },
    BuiltinDef { category: "Intl", name: "pluralCategories", entry: BuiltinEntry::Normal(intl::plural_categories) },
    BuiltinDef { category: "Intl", name: "avail", entry: BuiltinEntry::Normal(intl::available) },
    BuiltinDef { category: "Intl", name: "curdigits", entry: BuiltinEntry::Normal(intl::currency_digits) },
    BuiltinDef { category: "Intl", name: "nuKnown", entry: BuiltinEntry::Normal(intl::numbering_system) },
    BuiltinDef { category: "Intl", name: "nuDefault", entry: BuiltinEntry::Normal(intl::default_numbering_system) },
    BuiltinDef { category: "Intl", name: "list", entry: BuiltinEntry::Normal(intl::list_format) },
    BuiltinDef { category: "Intl", name: "rtf", entry: BuiltinEntry::Normal(intl::relative_format) },
    BuiltinDef { category: "Intl", name: "dur", entry: BuiltinEntry::Normal(intl::duration_format) },
    BuiltinDef { category: "Intl", name: "dtf", entry: BuiltinEntry::Normal(intl::date_format) },
    BuiltinDef { category: "Intl", name: "dtt", entry: BuiltinEntry::Normal(intl::date_text) },
    BuiltinDef { category: "Intl", name: "dtp", entry: BuiltinEntry::Normal(intl::date_pattern) },
    BuiltinDef { category: "Intl", name: "dtr", entry: BuiltinEntry::Normal(intl::date_range) },
    BuiltinDef { category: "Intl", name: "coll", entry: BuiltinEntry::Normal(intl::collate) },
    BuiltinDef { category: "Intl", name: "seg", entry: BuiltinEntry::Normal(intl::segment) },
    BuiltinDef { category: "Intl", name: "dname", entry: BuiltinEntry::Normal(intl::display_name) },
    BuiltinDef { category: "Intl", name: "lcase", entry: BuiltinEntry::Normal(intl::locale_case) },
    BuiltinDef { category: "Intl", name: "dget", entry: BuiltinEntry::Normal(intl::date_data) },
    BuiltinDef { category: "Generator", name: "self", entry: BuiltinEntry::Normal(iterator::receiver) },
    BuiltinDef {
        category: "RegExp",
        name: "symbol_search",
        entry: BuiltinEntry::Coerced(Method::Throwing(regexp::symbol_search), &[Arg::Object, Arg::Text], false),
    },
    BuiltinDef {
        category: "RegExp",
        name: "symbol_replace",
        entry: BuiltinEntry::Coerced(Method::Stepping(regexp::symbol_replace), &[Arg::Object, Arg::Text, Arg::ReplaceValue], false),
    },
    BuiltinDef {
        category: "RegExp",
        name: "symbol_split",
        entry: BuiltinEntry::Coerced(Method::Throwing(regexp::symbol_split), &[Arg::Object, Arg::Text, Arg::Uint32], false),
    },
    BuiltinDef {
        category: "RegExp",
        name: "get_global",
        entry: BuiltinEntry::Throwing(regexp::get_global),
    },
    BuiltinDef {
        category: "RegExp",
        name: "get_ignoreCase",
        entry: BuiltinEntry::Throwing(regexp::get_ignore_case),
    },
    BuiltinDef {
        category: "RegExp",
        name: "get_multiline",
        entry: BuiltinEntry::Throwing(regexp::get_multiline),
    },
    BuiltinDef {
        category: "RegExp",
        name: "get_dotAll",
        entry: BuiltinEntry::Throwing(regexp::get_dot_all),
    },
    BuiltinDef {
        category: "RegExp",
        name: "get_unicode",
        entry: BuiltinEntry::Throwing(regexp::get_unicode),
    },
    BuiltinDef {
        category: "RegExp",
        name: "get_unicodeSets",
        entry: BuiltinEntry::Throwing(regexp::get_unicode_sets),
    },
    BuiltinDef {
        category: "RegExp",
        name: "get_sticky",
        entry: BuiltinEntry::Throwing(regexp::get_sticky),
    },
    BuiltinDef {
        category: "Map",
        name: "get_size",
        entry: BuiltinEntry::Throwing(collections::map_get_size),
    },
    BuiltinDef {
        category: "Set",
        name: "get_size",
        entry: BuiltinEntry::Throwing(collections::set_get_size),
    },
    BuiltinDef {
        category: "RegExp",
        name: "get_hasIndices",
        entry: BuiltinEntry::Throwing(regexp::get_has_indices),
    },
    BuiltinDef {
        category: "RegExp",
        name: "get_source",
        entry: BuiltinEntry::Throwing(regexp::get_source),
    },
    BuiltinDef {
        category: "RegExp",
        name: "get_flags",
        entry: BuiltinEntry::Throwing(regexp::get_flags),
    },
    BuiltinDef {
        category: "RegExp",
        name: "legacy_get_paren1",
        entry: BuiltinEntry::Throwing(regexp_legacy::legacy_get_paren1),
    },
    BuiltinDef {
        category: "RegExp",
        name: "legacy_get_paren2",
        entry: BuiltinEntry::Throwing(regexp_legacy::legacy_get_paren2),
    },
    BuiltinDef {
        category: "RegExp",
        name: "legacy_get_paren3",
        entry: BuiltinEntry::Throwing(regexp_legacy::legacy_get_paren3),
    },
    BuiltinDef {
        category: "RegExp",
        name: "legacy_get_paren4",
        entry: BuiltinEntry::Throwing(regexp_legacy::legacy_get_paren4),
    },
    BuiltinDef {
        category: "RegExp",
        name: "legacy_get_paren5",
        entry: BuiltinEntry::Throwing(regexp_legacy::legacy_get_paren5),
    },
    BuiltinDef {
        category: "RegExp",
        name: "legacy_get_paren6",
        entry: BuiltinEntry::Throwing(regexp_legacy::legacy_get_paren6),
    },
    BuiltinDef {
        category: "RegExp",
        name: "legacy_get_paren7",
        entry: BuiltinEntry::Throwing(regexp_legacy::legacy_get_paren7),
    },
    BuiltinDef {
        category: "RegExp",
        name: "legacy_get_paren8",
        entry: BuiltinEntry::Throwing(regexp_legacy::legacy_get_paren8),
    },
    BuiltinDef {
        category: "RegExp",
        name: "legacy_get_paren9",
        entry: BuiltinEntry::Throwing(regexp_legacy::legacy_get_paren9),
    },
    BuiltinDef {
        category: "RegExp",
        name: "legacy_get_input",
        entry: BuiltinEntry::Throwing(regexp_legacy::legacy_get_input),
    },
    BuiltinDef {
        category: "RegExp",
        name: "legacy_set_input",
        entry: BuiltinEntry::Throwing(regexp_legacy::legacy_set_input),
    },
    BuiltinDef {
        category: "RegExp",
        name: "legacy_get_last_match",
        entry: BuiltinEntry::Throwing(regexp_legacy::legacy_get_last_match),
    },
    BuiltinDef {
        category: "RegExp",
        name: "legacy_get_last_paren",
        entry: BuiltinEntry::Throwing(regexp_legacy::legacy_get_last_paren),
    },
    BuiltinDef {
        category: "RegExp",
        name: "legacy_get_left_context",
        entry: BuiltinEntry::Throwing(regexp_legacy::legacy_get_left_context),
    },
    BuiltinDef {
        category: "RegExp",
        name: "legacy_get_right_context",
        entry: BuiltinEntry::Throwing(regexp_legacy::legacy_get_right_context),
    },
    // Map 0..3
    BuiltinDef {
        category: "Map",
        name: "create",
        entry: BuiltinEntry::Throwing(collections::map_construct),
    },
    BuiltinDef {
        category: "Map",
        name: "set",
        entry: BuiltinEntry::Throwing(collections::map_set),
    },
    BuiltinDef {
        category: "Map",
        name: "get",
        entry: BuiltinEntry::Throwing(collections::map_get),
    },
    BuiltinDef {
        category: "Map",
        name: "has",
        entry: BuiltinEntry::Throwing(collections::map_has),
    },
    BuiltinDef {
        category: "Map",
        name: "entries",
        entry: BuiltinEntry::Throwing(iterator::map_entries),
    },
    BuiltinDef {
        category: "Map",
        name: "values",
        entry: BuiltinEntry::Throwing(iterator::map_values),
    },
    BuiltinDef {
        category: "Map",
        name: "keys",
        entry: BuiltinEntry::Throwing(iterator::map_keys),
    },
    // Set 0..3
    BuiltinDef {
        category: "Set",
        name: "create",
        entry: BuiltinEntry::Throwing(collections::set_construct),
    },
    BuiltinDef {
        category: "Set",
        name: "add",
        entry: BuiltinEntry::Throwing(collections::set_add),
    },
    BuiltinDef {
        category: "Set",
        name: "has",
        entry: BuiltinEntry::Throwing(collections::set_has),
    },
    BuiltinDef {
        category: "Set",
        name: "entries",
        entry: BuiltinEntry::Throwing(iterator::set_entries),
    },
    BuiltinDef {
        category: "Set",
        name: "values",
        entry: BuiltinEntry::Throwing(iterator::set_values),
    },
    BuiltinDef {
        category: "Set",
        name: "keys",
        entry: BuiltinEntry::Throwing(iterator::set_keys),
    },
    BuiltinDef {
        category: "WeakMap",
        name: "create",
        entry: BuiltinEntry::Throwing(collections::weak_map_construct),
    },
    BuiltinDef { category: "Map", name: "getOrInsert", entry: BuiltinEntry::Throwing(collections::map_get_or_insert) },
    BuiltinDef { category: "Map", name: "getOrInsertComputed", entry: BuiltinEntry::Throwing(collections::map_get_or_insert_computed) },
    BuiltinDef { category: "WeakMap", name: "get", entry: BuiltinEntry::Throwing(collections::weak_map_get) },
    BuiltinDef { category: "WeakMap", name: "set", entry: BuiltinEntry::Throwing(collections::weak_map_set) },
    BuiltinDef { category: "WeakMap", name: "has", entry: BuiltinEntry::Throwing(collections::weak_map_has) },
    BuiltinDef { category: "WeakMap", name: "delete", entry: BuiltinEntry::Throwing(collections::weak_map_delete) },
    BuiltinDef { category: "WeakMap", name: "getOrInsert", entry: BuiltinEntry::Throwing(collections::weak_map_get_or_insert) },
    BuiltinDef { category: "WeakMap", name: "getOrInsertComputed", entry: BuiltinEntry::Throwing(collections::weak_map_get_or_insert_computed) },
    BuiltinDef { category: "WeakSet", name: "add", entry: BuiltinEntry::Throwing(collections::weak_set_add) },
    BuiltinDef { category: "WeakSet", name: "has", entry: BuiltinEntry::Throwing(collections::weak_set_has) },
    BuiltinDef { category: "WeakSet", name: "delete", entry: BuiltinEntry::Throwing(collections::weak_set_delete) },
    BuiltinDef { category: "Proxy", name: "revocable", entry: BuiltinEntry::Throwing(proxy::revocable) },
    BuiltinDef { category: "Proxy", name: "revoke", entry: BuiltinEntry::Throwing(proxy::revoke) },
    BuiltinDef { category: "Proxy", name: "homeOf", entry: BuiltinEntry::Normal(proxy::home_of) },
    BuiltinDef { category: "Proxy", name: "isForeignArray", entry: BuiltinEntry::Normal(proxy::is_foreign_array) },
    BuiltinDef { category: "Proxy", name: "applyCall", entry: BuiltinEntry::Throwing(proxy::apply_call) },
    BuiltinDef { category: "Proxy", name: "defineTrapped", entry: BuiltinEntry::Throwing(proxy::define_trapped) },
    BuiltinDef { category: "Proxy", name: "strictSet", entry: BuiltinEntry::Throwing(proxy::strict_set) },
    BuiltinDef { category: "Proxy", name: "throughHandler", entry: BuiltinEntry::Throwing(proxy::through_handler_call) },
    BuiltinDef { category: "WeakRef", name: "constructor", entry: BuiltinEntry::Throwing(weakref::weak_ref_constructor) },
    BuiltinDef { category: "WeakRef", name: "deref", entry: BuiltinEntry::Throwing(weakref::weak_ref_deref) },
    BuiltinDef { category: "FinalizationRegistry", name: "constructor", entry: BuiltinEntry::Throwing(weakref::finalization_registry_constructor) },
    BuiltinDef { category: "FinalizationRegistry", name: "register", entry: BuiltinEntry::Throwing(weakref::finalization_registry_register) },
    BuiltinDef { category: "FinalizationRegistry", name: "unregister", entry: BuiltinEntry::Throwing(weakref::finalization_registry_unregister) },
    BuiltinDef {
        category: "Proxy",
        name: "create",
        entry: BuiltinEntry::Throwing(proxy::create_checked),
    },
    BuiltinDef {
        category: "Proxy",
        name: "isProxy",
        entry: BuiltinEntry::Normal(proxy::is_proxy),
    },
    BuiltinDef {
        category: "Proxy",
        name: "has",
        entry: BuiltinEntry::Throwing(proxy::has),
    },
    BuiltinDef {
        category: "Proxy",
        name: "get",
        entry: BuiltinEntry::Throwing(proxy::get),
    },
    BuiltinDef {
        category: "Proxy",
        name: "set",
        entry: BuiltinEntry::Throwing(proxy::set),
    },
    BuiltinDef {
        category: "Proxy",
        name: "getOwnPropertyDescriptor",
        entry: BuiltinEntry::Throwing(proxy::get_own_property_descriptor),
    },
    BuiltinDef {
        category: "Proxy",
        name: "defineProperty",
        entry: BuiltinEntry::Throwing(proxy::define_property),
    },
    // Collection 0 (Map/Set .has shared)
    BuiltinDef {
        category: "Collection",
        name: "has",
        entry: BuiltinEntry::Throwing(collections::collection_has),
    },
    // String annex B HTML (small, strike, sub, sup) 0xB1..0xB4
    BuiltinDef {
        category: "String",
        name: "small",
        entry: BuiltinEntry::Coerced(Method::Plain(string::small), &[], true),
    },
    BuiltinDef {
        category: "String",
        name: "strike",
        entry: BuiltinEntry::Coerced(Method::Plain(string::strike), &[], true),
    },
    BuiltinDef {
        category: "String",
        name: "sub",
        entry: BuiltinEntry::Coerced(Method::Plain(string::sub), &[], true),
    },
    BuiltinDef {
        category: "String",
        name: "sup",
        entry: BuiltinEntry::Coerced(Method::Plain(string::sup), &[], true),
    },
    BuiltinDef {
        category: "String",
        name: "slice",
        entry: BuiltinEntry::Coerced(Method::Plain(string::slice), &[Arg::Integer, Arg::Integer], true),
    },
    BuiltinDef {
        category: "String",
        name: "indexOf",
        entry: BuiltinEntry::Coerced(Method::Plain(string::index_of), &[Arg::Text, Arg::Integer], true),
    },
    BuiltinDef {
        category: "String",
        name: "lastIndexOf",
        entry: BuiltinEntry::Coerced(Method::Plain(string::last_index_of), &[Arg::Text, Arg::Number], true),
    },
    BuiltinDef {
        category: "String",
        name: "concat",
        entry: BuiltinEntry::Coerced(Method::Plain(string::concat), &[Arg::TextRest], true),
    },
    BuiltinDef {
        category: "String",
        name: "localeCompare",
        entry: BuiltinEntry::Coerced(Method::Plain(string::locale_compare), &[Arg::Text], true),
    },
    BuiltinDef {
        category: "String",
        name: "normalize",
        entry: BuiltinEntry::Coerced(Method::Throwing(string::normalize), &[Arg::OptionalText], true),
    },
    BuiltinDef {
        category: "String",
        name: "isWellFormed",
        entry: BuiltinEntry::Coerced(Method::Plain(string::is_well_formed), &[], true),
    },
    BuiltinDef {
        category: "String",
        name: "toWellFormed",
        entry: BuiltinEntry::Coerced(Method::Plain(string::to_well_formed), &[], true),
    },
    BuiltinDef {
        category: "String",
        name: "valueOf",
        entry: BuiltinEntry::Throwing(string::this_string_value),
    },
    BuiltinDef {
        category: "String",
        name: "toString",
        entry: BuiltinEntry::Throwing(string::this_string_value),
    },
    BuiltinDef {
        category: "String",
        name: "fromCodePoint",
        entry: BuiltinEntry::Coerced(Method::Throwing(string::from_code_point), &[Arg::NumberRest], false),
    },
    BuiltinDef {
        category: "String",
        name: "raw",
        entry: BuiltinEntry::Throwing(string::raw_throwing),
    },
    BuiltinDef {
        category: "String",
        name: "substring",
        entry: BuiltinEntry::Coerced(Method::Plain(string::substring), &[Arg::Integer, Arg::Integer], true),
    },
    BuiltinDef {
        category: "String",
        name: "substr",
        entry: BuiltinEntry::Coerced(Method::Plain(string::substr), &[Arg::Integer, Arg::Integer], true),
    },
    BuiltinDef {
        category: "String",
        name: "trimStart",
        entry: BuiltinEntry::Coerced(Method::Plain(string::trim_left), &[], true),
    },
    BuiltinDef {
        category: "String",
        name: "trimEnd",
        entry: BuiltinEntry::Coerced(Method::Plain(string::trim_right), &[], true),
    },
    // Date 0..4
    BuiltinDef {
        category: "Date",
        name: "create",
        entry: BuiltinEntry::Throwing(date::create_converting),
    },
    BuiltinDef {
        category: "Date",
        name: "now",
        entry: BuiltinEntry::Normal(date::now),
    },
    BuiltinDef {
        category: "Date",
        name: "getTime",
        entry: BuiltinEntry::Date(date::get_time),
    },
    BuiltinDef {
        category: "Date",
        name: "toString",
        entry: BuiltinEntry::Date(date::to_string),
    },
    BuiltinDef {
        category: "Date",
        name: "toISOString",
        entry: BuiltinEntry::Throwing(date::to_iso_string_checked),
    },
    BuiltinDef {
        category: "Date",
        name: "getYear",
        entry: BuiltinEntry::Date(date::get_year),
    },
    BuiltinDef {
        category: "Date",
        name: "getFullYear",
        entry: BuiltinEntry::Date(date::get_full_year),
    },
    BuiltinDef {
        category: "Date",
        name: "setYear",
        entry: BuiltinEntry::DateSetter(&date::SET_YEAR),
    },
    BuiltinDef {
        category: "Date",
        name: "toGMTString",
        entry: BuiltinEntry::Date(date::to_gmt_string),
    },
    BuiltinDef {
        category: "Date",
        name: "valueOf",
        entry: BuiltinEntry::Date(date::get_time),
    },
    BuiltinDef {
        category: "Date",
        name: "toUTCString",
        entry: BuiltinEntry::Date(date::to_utc_string),
    },
    BuiltinDef {
        category: "Date",
        name: "toDateString",
        entry: BuiltinEntry::Date(date::to_date_string),
    },
    BuiltinDef {
        category: "Date",
        name: "toTimeString",
        entry: BuiltinEntry::Date(date::to_time_string),
    },
    BuiltinDef {
        category: "Date",
        name: "toLocaleString",
        entry: BuiltinEntry::Date(date::to_locale_string),
    },
    BuiltinDef {
        category: "Date",
        name: "toLocaleDateString",
        entry: BuiltinEntry::Date(date::to_locale_date_string),
    },
    BuiltinDef {
        category: "Date",
        name: "toLocaleTimeString",
        entry: BuiltinEntry::Date(date::to_locale_time_string),
    },
    BuiltinDef {
        category: "Date",
        name: "toJSON",
        entry: BuiltinEntry::Throwing(date::to_json),
    },
    BuiltinDef {
        category: "Date",
        name: "getDate",
        entry: BuiltinEntry::Date(date::get_date),
    },
    BuiltinDef {
        category: "Date",
        name: "getDay",
        entry: BuiltinEntry::Date(date::get_day),
    },
    BuiltinDef {
        category: "Date",
        name: "getHours",
        entry: BuiltinEntry::Date(date::get_hours),
    },
    BuiltinDef {
        category: "Date",
        name: "getMinutes",
        entry: BuiltinEntry::Date(date::get_minutes),
    },
    BuiltinDef {
        category: "Date",
        name: "getSeconds",
        entry: BuiltinEntry::Date(date::get_seconds),
    },
    BuiltinDef {
        category: "Date",
        name: "getMilliseconds",
        entry: BuiltinEntry::Date(date::get_milliseconds),
    },
    BuiltinDef {
        category: "Date",
        name: "getMonth",
        entry: BuiltinEntry::Date(date::get_month),
    },
    BuiltinDef {
        category: "Date",
        name: "getTimezoneOffset",
        entry: BuiltinEntry::Date(date::get_timezone_offset),
    },
    BuiltinDef {
        category: "Date",
        name: "getUTCFullYear",
        entry: BuiltinEntry::Date(date::get_utc_full_year),
    },
    BuiltinDef {
        category: "Date",
        name: "getUTCMonth",
        entry: BuiltinEntry::Date(date::get_utc_month),
    },
    BuiltinDef {
        category: "Date",
        name: "getUTCDate",
        entry: BuiltinEntry::Date(date::get_utc_date),
    },
    BuiltinDef {
        category: "Date",
        name: "getUTCDay",
        entry: BuiltinEntry::Date(date::get_utc_day),
    },
    BuiltinDef {
        category: "Date",
        name: "getUTCHours",
        entry: BuiltinEntry::Date(date::get_utc_hours),
    },
    BuiltinDef {
        category: "Date",
        name: "getUTCMinutes",
        entry: BuiltinEntry::Date(date::get_utc_minutes),
    },
    BuiltinDef {
        category: "Date",
        name: "getUTCSeconds",
        entry: BuiltinEntry::Date(date::get_utc_seconds),
    },
    BuiltinDef {
        category: "Date",
        name: "getUTCMilliseconds",
        entry: BuiltinEntry::Date(date::get_utc_milliseconds),
    },
    BuiltinDef {
        category: "Date",
        name: "setTime",
        entry: BuiltinEntry::DateSetter(&date::SET_TIME),
    },
    BuiltinDef {
        category: "Date",
        name: "setMilliseconds",
        entry: BuiltinEntry::DateSetter(&date::SET_MILLISECONDS),
    },
    BuiltinDef {
        category: "Date",
        name: "setSeconds",
        entry: BuiltinEntry::DateSetter(&date::SET_SECONDS),
    },
    BuiltinDef {
        category: "Date",
        name: "setMinutes",
        entry: BuiltinEntry::DateSetter(&date::SET_MINUTES),
    },
    BuiltinDef {
        category: "Date",
        name: "setHours",
        entry: BuiltinEntry::DateSetter(&date::SET_HOURS),
    },
    BuiltinDef {
        category: "Date",
        name: "setDate",
        entry: BuiltinEntry::DateSetter(&date::SET_DATE),
    },
    BuiltinDef {
        category: "Date",
        name: "setMonth",
        entry: BuiltinEntry::DateSetter(&date::SET_MONTH),
    },
    BuiltinDef {
        category: "Date",
        name: "setFullYear",
        entry: BuiltinEntry::DateSetter(&date::SET_FULL_YEAR),
    },
    BuiltinDef {
        category: "Date",
        name: "setUTCMilliseconds",
        entry: BuiltinEntry::DateSetter(&date::SET_UTC_MILLISECONDS),
    },
    BuiltinDef {
        category: "Date",
        name: "setUTCSeconds",
        entry: BuiltinEntry::DateSetter(&date::SET_UTC_SECONDS),
    },
    BuiltinDef {
        category: "Date",
        name: "setUTCMinutes",
        entry: BuiltinEntry::DateSetter(&date::SET_UTC_MINUTES),
    },
    BuiltinDef {
        category: "Date",
        name: "setUTCHours",
        entry: BuiltinEntry::DateSetter(&date::SET_UTC_HOURS),
    },
    BuiltinDef {
        category: "Date",
        name: "setUTCDate",
        entry: BuiltinEntry::DateSetter(&date::SET_UTC_DATE),
    },
    BuiltinDef {
        category: "Date",
        name: "setUTCMonth",
        entry: BuiltinEntry::DateSetter(&date::SET_UTC_MONTH),
    },
    BuiltinDef {
        category: "Date",
        name: "setUTCFullYear",
        entry: BuiltinEntry::DateSetter(&date::SET_UTC_FULL_YEAR),
    },
    BuiltinDef {
        category: "Date",
        name: "UTC",
        entry: BuiltinEntry::Numeric(date::utc),
    },
    BuiltinDef {
        category: "Date",
        name: "parse",
        entry: BuiltinEntry::Normal(date::parse),
    },
    BuiltinDef {
        category: "Symbol",
        name: "create",
        entry: BuiltinEntry::Throwing(symbol::create),
    },
    BuiltinDef {
        category: "Symbol",
        name: "for",
        entry: BuiltinEntry::Throwing(symbol::symbol_for),
    },
    BuiltinDef {
        category: "Symbol",
        name: "keyFor",
        entry: BuiltinEntry::Throwing(symbol::symbol_key_for),
    },
    BuiltinDef {
        category: "Error",
        name: "toString",
        entry: BuiltinEntry::Throwing(error::error_to_string_checked),
    },
    BuiltinDef {
        category: "Error",
        name: "ReferenceError",
        entry: BuiltinEntry::Throwing(error::reference_error_checked),
    },
    BuiltinDef {
        category: "Error",
        name: "TypeError",
        entry: BuiltinEntry::Throwing(error::type_error_checked),
    },
    BuiltinDef {
        category: "Error",
        name: "RangeError",
        entry: BuiltinEntry::Throwing(error::range_error_checked),
    },
    BuiltinDef {
        category: "Error",
        name: "SyntaxError",
        entry: BuiltinEntry::Throwing(error::syntax_error_checked),
    },
    BuiltinDef {
        category: "Error",
        name: "URIError",
        entry: BuiltinEntry::Throwing(error::uri_error_checked),
    },
    BuiltinDef {
        category: "Error",
        name: "EvalError",
        entry: BuiltinEntry::Throwing(error::eval_error_checked),
    },
    BuiltinDef {
        category: "$262",
        name: "createRealm",
        entry: BuiltinEntry::Throwing(dollar262::create_realm),
    },
    BuiltinDef {
        category: "$262",
        name: "evalScript",
        entry: BuiltinEntry::Throwing(dollar262::eval_script),
    },
    BuiltinDef {
        category: "$262",
        name: "gc",
        entry: BuiltinEntry::Throwing(dollar262::gc),
    },
    BuiltinDef {
        category: "$262",
        name: "detachArrayBuffer",
        entry: BuiltinEntry::Throwing(dollar262::detach_array_buffer),
    },
    BuiltinDef {
        category: "WasmNative",
        name: "compile",
        entry: BuiltinEntry::Throwing(wasm_native::compile),
    },
    BuiltinDef {
        category: "WasmNative",
        name: "moduleInfo",
        entry: BuiltinEntry::Throwing(wasm_native::module_info),
    },
    BuiltinDef {
        category: "WasmNative",
        name: "instantiate",
        entry: BuiltinEntry::Throwing(wasm_native::instantiate),
    },
    BuiltinDef {
        category: "WasmNative",
        name: "exports",
        entry: BuiltinEntry::Throwing(wasm_native::exports),
    },
    BuiltinDef {
        category: "WasmNative",
        name: "funcType",
        entry: BuiltinEntry::Throwing(wasm_native::func_type),
    },
    BuiltinDef {
        category: "WasmNative",
        name: "hostFunction",
        entry: BuiltinEntry::Throwing(wasm_native::host_function),
    },
    BuiltinDef {
        category: "WasmNative",
        name: "start",
        entry: BuiltinEntry::Throwing(wasm_native::start),
    },
    BuiltinDef {
        category: "WasmNative",
        name: "run",
        entry: BuiltinEntry::Throwing(wasm_native::run),
    },
    BuiltinDef {
        category: "WasmNative",
        name: "resume",
        entry: BuiltinEntry::Throwing(wasm_native::resume),
    },
    BuiltinDef {
        category: "WasmNative",
        name: "memoryNew",
        entry: BuiltinEntry::Throwing(wasm_native::memory_new),
    },
    BuiltinDef {
        category: "WasmNative",
        name: "memoryBuffer",
        entry: BuiltinEntry::Throwing(wasm_native::memory_buffer),
    },
    BuiltinDef {
        category: "WasmNative",
        name: "memoryGrow",
        entry: BuiltinEntry::Throwing(wasm_native::memory_grow),
    },
    BuiltinDef {
        category: "WasmNative",
        name: "tableNew",
        entry: BuiltinEntry::Throwing(wasm_native::table_new),
    },
    BuiltinDef {
        category: "WasmNative",
        name: "tableLength",
        entry: BuiltinEntry::Throwing(wasm_native::table_length),
    },
    BuiltinDef {
        category: "WasmNative",
        name: "tableGet",
        entry: BuiltinEntry::Throwing(wasm_native::table_get),
    },
    BuiltinDef {
        category: "WasmNative",
        name: "tableSet",
        entry: BuiltinEntry::Throwing(wasm_native::table_set),
    },
    BuiltinDef {
        category: "WasmNative",
        name: "tableGrow",
        entry: BuiltinEntry::Throwing(wasm_native::table_grow),
    },
    BuiltinDef {
        category: "WasmNative",
        name: "globalNew",
        entry: BuiltinEntry::Throwing(wasm_native::global_new),
    },
    BuiltinDef {
        category: "WasmNative",
        name: "globalGet",
        entry: BuiltinEntry::Throwing(wasm_native::global_get),
    },
    BuiltinDef {
        category: "WasmNative",
        name: "globalSet",
        entry: BuiltinEntry::Throwing(wasm_native::global_set),
    },
    BuiltinDef {
        category: "Global",
        name: "eval",
        entry: BuiltinEntry::Throwing(eval::eval),
    },
    BuiltinDef {
        category: "Global",
        name: "encodeURI",
        entry: BuiltinEntry::Coerced(Method::Throwing(encode::encode_uri_builtin), &[Arg::Text], false),
    },
    BuiltinDef {
        category: "Global",
        name: "__liora_template",
        entry: BuiltinEntry::Normal(string::template_strings),
    },
    BuiltinDef {
        category: "Global",
        name: "encodeURIComponent",
        entry: BuiltinEntry::Coerced(Method::Throwing(encode::encode_uri_component_builtin), &[Arg::Text], false),
    },
    BuiltinDef {
        category: "Global",
        name: "parseInt",
        entry: BuiltinEntry::Coerced(Method::Plain(number::parse_int), &[Arg::Text, Arg::Uint32], false),
    },
    BuiltinDef {
        category: "Global",
        name: "parseFloat",
        entry: BuiltinEntry::Textual(number::parse_float),
    },
    BuiltinDef {
        category: "Global",
        name: "decodeURI",
        entry: BuiltinEntry::Coerced(Method::Throwing(encode::decode_uri_builtin), &[Arg::Text], false),
    },
    BuiltinDef {
        category: "Global",
        name: "decodeURIComponent",
        entry: BuiltinEntry::Coerced(Method::Throwing(encode::decode_uri_component_builtin), &[Arg::Text], false),
    },
    BuiltinDef {
        category: "Global",
        name: "GeneratorFunction",
        entry: BuiltinEntry::Throwing(function_ctor::generator_constructor),
    },
    BuiltinDef {
        category: "Global",
        name: "AsyncGeneratorFunction",
        entry: BuiltinEntry::Throwing(function_ctor::async_generator_constructor),
    },
    BuiltinDef {
        category: "Global",
        name: "AsyncFunction",
        entry: BuiltinEntry::Throwing(function_ctor::async_constructor),
    },
    BuiltinDef {
        category: "Global",
        name: "Function",
        entry: BuiltinEntry::Throwing(function_ctor::function_constructor),
    },
    BuiltinDef {
        category: "Global",
        name: "isNaN",
        entry: BuiltinEntry::Positions(number::global_is_nan, &[0], false),
    },
    BuiltinDef {
        category: "Global",
        name: "isFinite",
        entry: BuiltinEntry::Positions(number::global_is_finite, &[0], false),
    },
    BuiltinDef {
        category: "Global",
        name: "BigInt",
        entry: BuiltinEntry::Throwing(stubs::bigint_constructor),
    },
    BuiltinDef { category: "BigInt", name: "asIntN", entry: BuiltinEntry::Coerced(Method::Throwing(stubs::bigint_as_int_n), &[Arg::Index, Arg::BigInt], false) },
    BuiltinDef { category: "BigInt", name: "asUintN", entry: BuiltinEntry::Coerced(Method::Throwing(stubs::bigint_as_uint_n), &[Arg::Index, Arg::BigInt], false) },
    BuiltinDef { category: "BigInt", name: "toString", entry: BuiltinEntry::Throwing(stubs::bigint_to_string) },
    BuiltinDef { category: "BigInt", name: "toLocaleString", entry: BuiltinEntry::Throwing(stubs::bigint_to_string) },
    BuiltinDef { category: "BigInt", name: "valueOf", entry: BuiltinEntry::Throwing(stubs::bigint_value_of) },
    BuiltinDef {
        category: "Global",
        name: "SharedArrayBuffer",
        entry: BuiltinEntry::Throwing(stubs::unsupported_shared_array_buffer),
    },
    BuiltinDef { category: "ShadowRealm", name: "open", entry: BuiltinEntry::Normal(shadow_realm::open) },
    BuiltinDef { category: "ShadowRealm", name: "isRealm", entry: BuiltinEntry::Normal(shadow_realm::is_realm) },
    BuiltinDef { category: "ShadowRealm", name: "keep", entry: BuiltinEntry::Normal(shadow_realm::keep) },
    BuiltinDef { category: "ShadowRealm", name: "wrapperOf", entry: BuiltinEntry::Normal(shadow_realm::wrapper_of) },
    BuiltinDef { category: "ShadowRealm", name: "importer", entry: BuiltinEntry::Normal(shadow_realm::importer) },
    BuiltinDef { category: "ShadowRealm", name: "describe", entry: BuiltinEntry::Normal(shadow_realm::describe) },
    BuiltinDef { category: "ShadowRealm", name: "evaluate", entry: BuiltinEntry::Throwing(shadow_realm::evaluate) },
    BuiltinDef { category: "Using", name: "open", entry: BuiltinEntry::Throwing(using::open) },
    BuiltinDef { category: "Using", name: "add", entry: BuiltinEntry::Throwing(using::add) },
    BuiltinDef { category: "Using", name: "fail", entry: BuiltinEntry::Throwing(using::fail) },
    BuiltinDef { category: "Using", name: "close", entry: BuiltinEntry::Throwing(using::close) },
    BuiltinDef { category: "Using", name: "close_async", entry: BuiltinEntry::Throwing(using::close_async) },
    BuiltinDef { category: "Using", name: "install", entry: BuiltinEntry::Throwing(using::install) },
    BuiltinDef {
        category: "Iterator",
        name: "from",
        entry: BuiltinEntry::Throwing(iterator_from::from),
    },
    BuiltinDef {
        category: "Global",
        name: "instanceofOp",
        entry: BuiltinEntry::Throwing(instanceof::instanceof_op),
    },
    BuiltinDef {
        category: "Iterator",
        name: "constructor",
        entry: BuiltinEntry::Throwing(iterator::constructor),
    },
    BuiltinDef {
        category: "Iterator",
        name: "wrapNext",
        entry: BuiltinEntry::Throwing(iterator_from::wrap_next),
    },
    BuiltinDef {
        category: "Iterator",
        name: "wrapReturn",
        entry: BuiltinEntry::Throwing(iterator_from::wrap_return),
    },
    BuiltinDef {
        category: "Iterator",
        name: "prototypeIterator",
        entry: BuiltinEntry::Throwing(iterator::prototype_iterator),
    },
    BuiltinDef {
        category: "Iterator",
        name: "prototypeDispose",
        entry: BuiltinEntry::Throwing(iterator::prototype_dispose),
    },
    BuiltinDef {
        category: "Iterator",
        name: "prototypeToStringTagGet",
        entry: BuiltinEntry::Throwing(iterator::prototype_to_string_tag_get),
    },
    BuiltinDef {
        category: "Iterator",
        name: "prototypeToStringTagSet",
        entry: BuiltinEntry::Throwing(iterator::prototype_to_string_tag_set),
    },
    BuiltinDef {
        category: "Iterator",
        name: "prototypeConstructorGet",
        entry: BuiltinEntry::Throwing(iterator::prototype_constructor_get),
    },
    BuiltinDef {
        category: "Iterator",
        name: "prototypeConstructorSet",
        entry: BuiltinEntry::Throwing(iterator::prototype_constructor_set),
    },
    BuiltinDef {
        category: "Atomics",
        name: "op",
        entry: BuiltinEntry::Throwing(stubs::unsupported_atomics),
    },
    BuiltinDef {
        category: "Reflect",
        name: "get",
        entry: BuiltinEntry::Throwing(reflect::reflect_get),
    },
    BuiltinDef {
        category: "Reflect",
        name: "set",
        entry: BuiltinEntry::Throwing(reflect::reflect_set),
    },
    BuiltinDef {
        category: "Reflect",
        name: "apply",
        entry: BuiltinEntry::Throwing(reflect::reflect_apply),
    },
    BuiltinDef {
        category: "Reflect",
        name: "construct",
        entry: BuiltinEntry::Throwing(reflect::reflect_construct),
    },
    BuiltinDef {
        category: "Reflect",
        name: "getOwnPropertyDescriptor",
        entry: BuiltinEntry::Throwing(reflect::reflect_get_own_property_descriptor),
    },
    BuiltinDef {
        category: "Reflect",
        name: "defineProperty",
        entry: BuiltinEntry::Throwing(reflect::reflect_define_property),
    },
    BuiltinDef {
        category: "Reflect",
        name: "has",
        entry: BuiltinEntry::Throwing(reflect::reflect_has),
    },
    BuiltinDef {
        category: "Reflect",
        name: "deleteProperty",
        entry: BuiltinEntry::Throwing(proxy::reflect_delete_property),
    },
    BuiltinDef {
        category: "Object",
        name: "toString",
        entry: BuiltinEntry::Throwing(object::to_string_op),
    },
    BuiltinDef {
        category: "Object",
        name: "getOwnPropertyDescriptor",
        entry: BuiltinEntry::Throwing(proxy::own_descriptor),
    },
    BuiltinDef {
        category: "Object",
        name: "getOwnPropertyNames",
        entry: BuiltinEntry::Throwing(proxy::object_get_own_property_names),
    },
    BuiltinDef {
        category: "Object",
        name: "getOwnPropertySymbols",
        entry: BuiltinEntry::Throwing(object::object_get_own_property_symbols),
    },
    BuiltinDef {
        category: "Object",
        name: "defineProperty",
        entry: BuiltinEntry::Throwing(object::object_descriptors::define_property_checked),
    },
    BuiltinDef {
        category: "Object",
        name: "defineProperties",
        entry: BuiltinEntry::Throwing(object::object_descriptors::define_properties_checked),
    },
    BuiltinDef {
        category: "Host",
        name: "timeout",
        entry: BuiltinEntry::Throwing(timeout::timeout),
    },
    BuiltinDef {
        category: "Global",
        name: "escape",
        entry: BuiltinEntry::Coerced(Method::Plain(encode::escape_builtin), &[Arg::Text], false),
    },
    BuiltinDef {
        category: "Global",
        name: "unescape",
        entry: BuiltinEntry::Coerced(Method::Plain(encode::unescape_builtin), &[Arg::Text], false),
    },
    BuiltinDef {
        category: "Function",
        name: "call",
        entry: BuiltinEntry::Throwing(function_proto::function_call),
    },
    BuiltinDef {
        category: "Function",
        name: "apply",
        entry: BuiltinEntry::Throwing(function_proto::function_apply),
    },
    BuiltinDef {
        category: "Function",
        name: "toString",
        entry: BuiltinEntry::Throwing(function_proto::function_to_string),
    },
    BuiltinDef {
        category: "Function",
        name: "[Symbol.hasInstance]",
        entry: BuiltinEntry::Throwing(function_proto::function_has_instance),
    },
    BuiltinDef {
        category: "Function",
        name: "prototypeCall",
        entry: BuiltinEntry::Throwing(function_proto::prototype_call),
    },
    BuiltinDef {
        category: "Function",
        name: "bind",
        entry: BuiltinEntry::Throwing(function_proto::function_bind),
    },
    BuiltinDef {
        category: "AsyncGenerator",
        name: "next",
        entry: BuiltinEntry::Throwing(generator::async_next),
    },
    BuiltinDef {
        category: "AsyncGenerator",
        name: "return",
        entry: BuiltinEntry::Throwing(generator::async_return),
    },
    BuiltinDef {
        category: "AsyncGenerator",
        name: "throw",
        entry: BuiltinEntry::Throwing(generator::async_throw),
    },
    BuiltinDef {
        category: "Generator",
        name: "next",
        entry: BuiltinEntry::Throwing(generator::next),
    },
    BuiltinDef {
        category: "Generator",
        name: "return",
        entry: BuiltinEntry::Throwing(generator::generator_return),
    },
    BuiltinDef {
        category: "Generator",
        name: "throw",
        entry: BuiltinEntry::Throwing(generator::generator_throw),
    },
    BuiltinDef {
        category: "Iterator",
        name: "getIterator",
        entry: BuiltinEntry::Throwing(iterator::get_iterator),
    },
    BuiltinDef {
        category: "Iterator",
        name: "checkResult",
        entry: BuiltinEntry::Throwing(iterator::check_result),
    },
    BuiltinDef {
        category: "Iterator",
        name: "arrayNext",
        entry: BuiltinEntry::Throwing(iterator::array_next),
    },
    BuiltinDef {
        category: "Iterator",
        name: "stringNext",
        entry: BuiltinEntry::Throwing(iterator::string_next),
    },
    BuiltinDef {
        category: "Iterator",
        name: "isFastArray",
        entry: BuiltinEntry::Normal(iterator::is_fast_array),
    },
    BuiltinDef { category: "Iterator", name: "getLoopIterator", entry: BuiltinEntry::Throwing(iterator::get_loop_iterator) },
    BuiltinDef { category: "Iterator", name: "close", entry: BuiltinEntry::Normal(iterator::close) },
    BuiltinDef { category: "Iterator", name: "requireResult", entry: BuiltinEntry::Throwing(iterator::require_result) },
    BuiltinDef { category: "Iterator", name: "requireObject", entry: BuiltinEntry::Throwing(iterator::require_object) },
    BuiltinDef { category: "Iterator", name: "matches", entry: BuiltinEntry::Normal(iterator::matches) },
    BuiltinDef { category: "Iterator", name: "regExpStringNext", entry: BuiltinEntry::Throwing(iterator::regexp_string_next) },
    BuiltinDef { category: "Symbol", name: "species", entry: BuiltinEntry::Normal(iterator::receiver) },
    BuiltinDef {
        category: "Iterator",
        name: "mapNext",
        entry: BuiltinEntry::Throwing(iterator::map_next),
    },
    BuiltinDef {
        category: "Iterator",
        name: "setNext",
        entry: BuiltinEntry::Throwing(iterator::set_next),
    },
    BuiltinDef {
        category: "Promise",
        name: "constructor",
        entry: BuiltinEntry::Throwing(promise::promise_constructor),
    },
    BuiltinDef {
        category: "Promise",
        name: "resolve_static",
        entry: BuiltinEntry::Throwing(promise::promise_resolve_static),
    },
    BuiltinDef {
        category: "Promise",
        name: "reject_static",
        entry: BuiltinEntry::Throwing(promise::promise_reject_static),
    },
    BuiltinDef {
        category: "Promise",
        name: "resolve_fn",
        entry: BuiltinEntry::Throwing(promise::resolve_fn),
    },
    BuiltinDef {
        category: "Promise",
        name: "reject_fn",
        entry: BuiltinEntry::Throwing(promise::reject_fn),
    },
    BuiltinDef {
        category: "Promise",
        name: "then",
        entry: BuiltinEntry::Throwing(promise::promise_then),
    },
    // For `realm/generic.js`: `then` and the promise check without the protocol around them.
    // For `realm/array_spec.js`: the native sort and join, which it runs on arrays of its own.
    BuiltinDef { category: "ArrayNative", name: "sort", entry: BuiltinEntry::Throwing(array_callbacks::sort) },
    BuiltinDef { category: "ArrayNative", name: "join", entry: BuiltinEntry::Normal(array::join) },
    BuiltinDef { category: "ArrayNative", name: "group", entry: BuiltinEntry::Normal(group_by::add_to_group) },
    BuiltinDef { category: "Promise", name: "performThen", entry: BuiltinEntry::Throwing(promise::promise_then) },
    BuiltinDef { category: "Promise", name: "isPromise", entry: BuiltinEntry::Normal(promise::is_promise) },
    BuiltinDef {
        category: "Promise",
        name: "catch",
        entry: BuiltinEntry::Throwing(promise::promise_catch),
    },
    BuiltinDef {
        category: "Promise",
        name: "finally",
        entry: BuiltinEntry::Throwing(promise::promise_finally),
    },
    BuiltinDef {
        category: "Promise",
        name: "all",
        entry: BuiltinEntry::Throwing(promise::promise_all),
    },
    BuiltinDef {
        category: "Compat",
        name: "require",
        entry: BuiltinEntry::Normal(compat::require),
    },
    BuiltinDef {
        category: "Host",
        name: "call",
        entry: BuiltinEntry::Throwing(host::call),
    },
    BuiltinDef {
        category: "RegExp",
        name: "toString",
        entry: BuiltinEntry::Normal(regexp_ops::to_string),
    },
    BuiltinDef {
        category: "Symbol",
        name: "toString",
        entry: BuiltinEntry::Throwing(symbol::symbol_to_string),
    },
    BuiltinDef {
        category: "Symbol",
        name: "valueOf",
        entry: BuiltinEntry::Throwing(symbol::symbol_value_of),
    },
    BuiltinDef { category: "Symbol", name: "toPrimitive", entry: BuiltinEntry::Throwing(symbol::symbol_value_of) },
    BuiltinDef { category: "Symbol", name: "description", entry: BuiltinEntry::Throwing(symbol::symbol_description) },
    BuiltinDef {
        category: "TypedArray",
        name: "Int8Array",
        entry: BuiltinEntry::Throwing(typed_array::int8_array),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "Uint8Array",
        entry: BuiltinEntry::Throwing(typed_array::uint8_array),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "Uint8ClampedArray",
        entry: BuiltinEntry::Throwing(typed_array::uint8_clamped_array),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "Int16Array",
        entry: BuiltinEntry::Throwing(typed_array::int16_array),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "Uint16Array",
        entry: BuiltinEntry::Throwing(typed_array::uint16_array),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "Int32Array",
        entry: BuiltinEntry::Throwing(typed_array::int32_array),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "Uint32Array",
        entry: BuiltinEntry::Throwing(typed_array::uint32_array),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "Float16Array",
        entry: BuiltinEntry::Throwing(typed_array::float16_array),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "Float32Array",
        entry: BuiltinEntry::Throwing(typed_array::float32_array),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "Float64Array",
        entry: BuiltinEntry::Throwing(typed_array::float64_array),
    },
    BuiltinDef { category: "TypedKernel", name: "taKind", entry: BuiltinEntry::Throwing(typed_kernel::ta_kind) },
    BuiltinDef { category: "TypedKernel", name: "taLength", entry: BuiltinEntry::Throwing(typed_kernel::ta_length) },
    BuiltinDef { category: "TypedKernel", name: "taOffset", entry: BuiltinEntry::Throwing(typed_kernel::ta_offset) },
    BuiltinDef { category: "TypedKernel", name: "taBuffer", entry: BuiltinEntry::Throwing(typed_kernel::ta_buffer) },
    BuiltinDef { category: "TypedKernel", name: "taTracking", entry: BuiltinEntry::Throwing(typed_kernel::ta_tracking) },
    BuiltinDef { category: "TypedKernel", name: "taNew", entry: BuiltinEntry::Throwing(typed_kernel::ta_new) },
    BuiltinDef { category: "TypedKernel", name: "taCopy", entry: BuiltinEntry::Throwing(typed_kernel::ta_copy) },
    BuiltinDef { category: "TypedKernel", name: "taSort", entry: BuiltinEntry::Throwing(typed_kernel::ta_sort) },
    BuiltinDef { category: "TypedKernel", name: "taSearch", entry: BuiltinEntry::Throwing(typed_kernel::ta_search) },
    BuiltinDef { category: "TypedKernel", name: "taFill", entry: BuiltinEntry::Throwing(typed_kernel::ta_fill) },
    BuiltinDef { category: "TypedKernel", name: "taReverse", entry: BuiltinEntry::Throwing(typed_kernel::ta_reverse) },
    BuiltinDef { category: "TypedKernel", name: "taJoin", entry: BuiltinEntry::Throwing(typed_kernel::ta_join) },
    BuiltinDef { category: "TypedKernel", name: "taFromList", entry: BuiltinEntry::Throwing(typed_kernel::ta_from_list) },
    BuiltinDef { category: "TypedKernel", name: "taMap", entry: BuiltinEntry::Throwing(typed_kernel::ta_map) },
    BuiltinDef { category: "TypedKernel", name: "taFilter", entry: BuiltinEntry::Throwing(typed_kernel::ta_filter) },
    BuiltinDef { category: "TypedKernel", name: "taSortBy", entry: BuiltinEntry::Throwing(typed_kernel::ta_sort_by) },
    BuiltinDef { category: "TypedKernel", name: "bufKind", entry: BuiltinEntry::Throwing(typed_kernel::buf_kind) },
    BuiltinDef { category: "TypedKernel", name: "bufState", entry: BuiltinEntry::Throwing(typed_kernel::buf_state) },
    BuiltinDef { category: "TypedKernel", name: "bufLength", entry: BuiltinEntry::Throwing(typed_kernel::buf_length) },
    BuiltinDef { category: "TypedKernel", name: "bufMax", entry: BuiltinEntry::Throwing(typed_kernel::buf_max) },
    BuiltinDef { category: "TypedKernel", name: "bufNew", entry: BuiltinEntry::Throwing(typed_kernel::buf_new) },
    BuiltinDef { category: "TypedKernel", name: "bufResize", entry: BuiltinEntry::Throwing(typed_kernel::buf_resize) },
    BuiltinDef { category: "TypedKernel", name: "bufCopy", entry: BuiltinEntry::Throwing(typed_kernel::buf_copy) },
    BuiltinDef { category: "TypedKernel", name: "bufTransfer", entry: BuiltinEntry::Throwing(typed_kernel::buf_transfer) },
    BuiltinDef { category: "TypedKernel", name: "bufFreeze", entry: BuiltinEntry::Throwing(typed_kernel::buf_freeze) },
    BuiltinDef { category: "TypedKernel", name: "atomicRmw", entry: BuiltinEntry::Throwing(agent::rmw) },
    BuiltinDef { category: "TypedKernel", name: "atomicCompareExchange", entry: BuiltinEntry::Throwing(agent::compare_exchange) },
    BuiltinDef { category: "TypedKernel", name: "atomicLoad", entry: BuiltinEntry::Throwing(agent::load) },
    BuiltinDef { category: "TypedKernel", name: "atomicStore", entry: BuiltinEntry::Throwing(agent::store) },
    BuiltinDef { category: "TypedKernel", name: "atomicWait", entry: BuiltinEntry::Throwing(agent::wait) },
    BuiltinDef { category: "TypedKernel", name: "atomicNotify", entry: BuiltinEntry::Throwing(agent::notify) },
    BuiltinDef { category: "TypedKernel", name: "atomicWaitAsync", entry: BuiltinEntry::Throwing(agent::wait_async) },
    BuiltinDef { category: "$262", name: "agentStart", entry: BuiltinEntry::Throwing(agent::agent_start) },
    BuiltinDef { category: "$262", name: "agentBroadcast", entry: BuiltinEntry::Throwing(agent::agent_broadcast) },
    BuiltinDef { category: "$262", name: "agentGetReport", entry: BuiltinEntry::Throwing(agent::agent_get_report) },
    BuiltinDef { category: "$262", name: "agentSleep", entry: BuiltinEntry::Throwing(agent::agent_sleep) },
    BuiltinDef { category: "$262", name: "agentNow", entry: BuiltinEntry::Throwing(agent::agent_now) },
    BuiltinDef { category: "$262", name: "agentReceive", entry: BuiltinEntry::Throwing(agent::agent_receive) },
    BuiltinDef { category: "$262", name: "agentReport", entry: BuiltinEntry::Throwing(agent::agent_report) },
    BuiltinDef { category: "$262", name: "agentLeaving", entry: BuiltinEntry::Throwing(agent::agent_leaving) },
    BuiltinDef { category: "$262", name: "agentDeliver", entry: BuiltinEntry::Throwing(agent::agent_deliver) },
    BuiltinDef { category: "TypedKernel", name: "dvNew", entry: BuiltinEntry::Throwing(typed_kernel::dv_new) },
    BuiltinDef { category: "TypedKernel", name: "dvLength", entry: BuiltinEntry::Throwing(typed_kernel::dv_length) },
    BuiltinDef { category: "TypedKernel", name: "dvOffset", entry: BuiltinEntry::Throwing(typed_kernel::dv_offset) },
    BuiltinDef { category: "TypedKernel", name: "dvBuffer", entry: BuiltinEntry::Throwing(typed_kernel::dv_buffer) },
    BuiltinDef { category: "TypedArray", name: "BigInt64Array", entry: BuiltinEntry::Throwing(typed_array::bigint64_array) },
    BuiltinDef { category: "TypedArray", name: "BigUint64Array", entry: BuiltinEntry::Throwing(typed_array::biguint64_array) },
    BuiltinDef { category: "TypedArray", name: "getBigInt64", entry: BuiltinEntry::Throwing(typed_array::get_big_int64) },
    BuiltinDef { category: "TypedArray", name: "setBigInt64", entry: BuiltinEntry::Throwing(typed_array::set_big_int64) },
    BuiltinDef { category: "TypedArray", name: "getBigUint64", entry: BuiltinEntry::Throwing(typed_array::get_big_uint64) },
    BuiltinDef { category: "TypedArray", name: "setBigUint64", entry: BuiltinEntry::Throwing(typed_array::set_big_uint64) },
    BuiltinDef {
        category: "TypedArray",
        name: "ArrayBuffer",
        entry: BuiltinEntry::Throwing(typed_array::array_buffer),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "DataView",
        entry: BuiltinEntry::Throwing(typed_array::data_view),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "subarray",
        entry: BuiltinEntry::Throwing(typed_array::subarray),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "at",
        entry: BuiltinEntry::Throwing(typed_array::at),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "values",
        entry: BuiltinEntry::Throwing(typed_array::values),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "keys",
        entry: BuiltinEntry::Throwing(typed_array::keys),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "entries",
        entry: BuiltinEntry::Throwing(typed_array::entries),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "TypedArrayAbstract",
        entry: BuiltinEntry::Throwing(typed_array::abstract_typed_array),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "ta_buffer",
        entry: BuiltinEntry::Throwing(typed_array::ta_buffer),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "ta_byte_length",
        entry: BuiltinEntry::Throwing(typed_array::ta_byte_length),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "ta_byte_offset",
        entry: BuiltinEntry::Throwing(typed_array::ta_byte_offset),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "ta_length",
        entry: BuiltinEntry::Throwing(typed_array::ta_length),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "ta_to_string_tag",
        entry: BuiltinEntry::Throwing(typed_array::ta_to_string_tag),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "ab_byte_length",
        entry: BuiltinEntry::Throwing(typed_array::ab_byte_length),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "ab_max_byte_length",
        entry: BuiltinEntry::Throwing(typed_array::ab_max_byte_length),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "ab_resizable",
        entry: BuiltinEntry::Throwing(typed_array::ab_resizable),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "ab_detached",
        entry: BuiltinEntry::Throwing(typed_array::ab_detached),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "dv_buffer",
        entry: BuiltinEntry::Throwing(typed_array::dv_buffer),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "dv_byte_length",
        entry: BuiltinEntry::Throwing(typed_array::dv_byte_length),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "dv_byte_offset",
        entry: BuiltinEntry::Throwing(typed_array::dv_byte_offset),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "getFloat16",
        entry: BuiltinEntry::Throwing(typed_array::get_float16),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "setFloat16",
        entry: BuiltinEntry::Throwing(typed_array::set_float16),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "getInt8",
        entry: BuiltinEntry::Throwing(typed_array::get_int8),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "setInt8",
        entry: BuiltinEntry::Throwing(typed_array::set_int8),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "getUint8",
        entry: BuiltinEntry::Throwing(typed_array::get_uint8),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "setUint8",
        entry: BuiltinEntry::Throwing(typed_array::set_uint8),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "getInt16",
        entry: BuiltinEntry::Throwing(typed_array::get_int16),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "setInt16",
        entry: BuiltinEntry::Throwing(typed_array::set_int16),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "getUint16",
        entry: BuiltinEntry::Throwing(typed_array::get_uint16),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "setUint16",
        entry: BuiltinEntry::Throwing(typed_array::set_uint16),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "getInt32",
        entry: BuiltinEntry::Throwing(typed_array::get_int32),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "setInt32",
        entry: BuiltinEntry::Throwing(typed_array::set_int32),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "getUint32",
        entry: BuiltinEntry::Throwing(typed_array::get_uint32),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "setUint32",
        entry: BuiltinEntry::Throwing(typed_array::set_uint32),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "getFloat32",
        entry: BuiltinEntry::Throwing(typed_array::get_float32),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "setFloat32",
        entry: BuiltinEntry::Throwing(typed_array::set_float32),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "getFloat64",
        entry: BuiltinEntry::Throwing(typed_array::get_float64),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "setFloat64",
        entry: BuiltinEntry::Throwing(typed_array::set_float64),
    },
    BuiltinDef {
        category: "TypedArray",
        name: "isView",
        entry: BuiltinEntry::Normal(typed_array::array_buffer_is_view),
    },
    BuiltinDef {
        category: "Map",
        name: "delete",
        entry: BuiltinEntry::Throwing(collections::map_delete),
    },
    BuiltinDef {
        category: "Map",
        name: "clear",
        entry: BuiltinEntry::Throwing(collections::map_clear),
    },
    BuiltinDef {
        category: "Map",
        name: "forEach",
        entry: BuiltinEntry::Throwing(collections::map_for_each),
    },
    BuiltinDef {
        category: "Set",
        name: "delete",
        entry: BuiltinEntry::Throwing(collections::set_delete),
    },
    BuiltinDef {
        category: "Set",
        name: "clear",
        entry: BuiltinEntry::Throwing(collections::set_clear),
    },
    BuiltinDef {
        category: "Set",
        name: "forEach",
        entry: BuiltinEntry::Throwing(collections::set_for_each),
    },
    BuiltinDef {
        category: "WeakSet",
        name: "create",
        entry: BuiltinEntry::Throwing(collections::weak_set_construct),
    },
    BuiltinDef {
        category: "Array",
        name: "appendOne",
        entry: BuiltinEntry::Normal(array_callbacks::append_one),
    },
    BuiltinDef {
        category: "Object",
        name: "forInKeys",
        entry: BuiltinEntry::Normal(for_in::keys),
    },
    BuiltinDef {
        category: "Object",
        name: "forInLive",
        entry: BuiltinEntry::Normal(for_in::live),
    },
    BuiltinDef { category: "Array", name: "appendElements", entry: BuiltinEntry::Normal(array_callbacks::append_elements) },
    BuiltinDef {
        category: "Array",
        name: "appendSpread",
        entry: BuiltinEntry::Throwing(array_callbacks::append_spread),
    },
    BuiltinDef {
        category: "Promise",
        name: "allSettled",
        entry: BuiltinEntry::Throwing(promise::promise_all_settled),
    },
    BuiltinDef {
        category: "Promise",
        name: "race",
        entry: BuiltinEntry::Throwing(promise::promise_race),
    },
    BuiltinDef {
        category: "Promise",
        name: "any",
        entry: BuiltinEntry::Throwing(promise::promise_any),
    },
    BuiltinDef {
        category: "Promise",
        name: "withResolvers",
        entry: BuiltinEntry::Throwing(promise::with_resolvers),
    },
    BuiltinDef {
        category: "Promise",
        name: "asyncGenDrain",
        entry: BuiltinEntry::Throwing(generator::async_gen_drain),
    },
    BuiltinDef {
        category: "Promise",
        name: "asyncResume",
        entry: BuiltinEntry::Throwing(promise::async_resume),
    },
    BuiltinDef {
        category: "Promise",
        name: "asyncThrow",
        entry: BuiltinEntry::Throwing(promise::async_throw),
    },
    BuiltinDef {
        category: "Promise",
        name: "finallyStep",
        entry: BuiltinEntry::Throwing(promise::finally_step),
    },
    BuiltinDef {
        category: "Promise",
        name: "passOutcome",
        entry: BuiltinEntry::Throwing(promise::pass_outcome),
    },
    BuiltinDef {
        category: "Promise",
        name: "allResolveElement",
        entry: BuiltinEntry::Throwing(promise::all_resolve_element),
    },
    BuiltinDef {
        category: "Promise",
        name: "allSettledFulfilled",
        entry: BuiltinEntry::Throwing(promise::all_settled_fulfilled),
    },
    BuiltinDef {
        category: "Promise",
        name: "allSettledRejected",
        entry: BuiltinEntry::Throwing(promise::all_settled_rejected),
    },
    BuiltinDef {
        category: "Promise",
        name: "anyRejectElement",
        entry: BuiltinEntry::Throwing(promise::any_reject_element),
    },
    BuiltinDef {
        category: "Set",
        name: "union",
        entry: BuiltinEntry::Throwing(set_methods::union),
    },
    BuiltinDef {
        category: "Set",
        name: "intersection",
        entry: BuiltinEntry::Throwing(set_methods::intersection),
    },
    BuiltinDef {
        category: "Set",
        name: "difference",
        entry: BuiltinEntry::Throwing(set_methods::difference),
    },
    BuiltinDef {
        category: "Set",
        name: "symmetricDifference",
        entry: BuiltinEntry::Throwing(set_methods::symmetric_difference),
    },
    BuiltinDef {
        category: "Set",
        name: "isSubsetOf",
        entry: BuiltinEntry::Throwing(set_methods::is_subset_of),
    },
    BuiltinDef {
        category: "Set",
        name: "isSupersetOf",
        entry: BuiltinEntry::Throwing(set_methods::is_superset_of),
    },
    BuiltinDef {
        category: "Set",
        name: "isDisjointFrom",
        entry: BuiltinEntry::Throwing(set_methods::is_disjoint_from),
    },
    BuiltinDef {
        category: "Object",
        name: "groupBy",
        entry: BuiltinEntry::Throwing(group_by::object_group_by),
    },
    BuiltinDef {
        category: "Map",
        name: "groupBy",
        entry: BuiltinEntry::Throwing(group_by::map_group_by),
    },
    BuiltinDef {
        category: "Object",
        name: "getOwnPropertyDescriptors",
        entry: BuiltinEntry::Throwing(object::object_descriptors::get_own_property_descriptors),
    },
    BuiltinDef {
        category: "Iterator",
        name: "map",
        entry: BuiltinEntry::Throwing(iterator_helpers::map),
    },
    BuiltinDef {
        category: "Iterator",
        name: "filter",
        entry: BuiltinEntry::Throwing(iterator_helpers::filter),
    },
    BuiltinDef {
        category: "Iterator",
        name: "take",
        entry: BuiltinEntry::Throwing(iterator_helpers::take),
    },
    BuiltinDef {
        category: "Iterator",
        name: "drop",
        entry: BuiltinEntry::Throwing(iterator_helpers::drop_elements),
    },
    BuiltinDef {
        category: "Iterator",
        name: "flatMap",
        entry: BuiltinEntry::Throwing(iterator_helpers::flat_map),
    },
    BuiltinDef {
        category: "Iterator",
        name: "reduce",
        entry: BuiltinEntry::Throwing(iterator_helpers::reduce),
    },
    BuiltinDef {
        category: "Iterator",
        name: "toArray",
        entry: BuiltinEntry::Throwing(iterator_helpers::to_array),
    },
    BuiltinDef {
        category: "Iterator",
        name: "forEach",
        entry: BuiltinEntry::Throwing(iterator_helpers::for_each),
    },
    BuiltinDef {
        category: "Iterator",
        name: "some",
        entry: BuiltinEntry::Throwing(iterator_helpers::some),
    },
    BuiltinDef {
        category: "Iterator",
        name: "every",
        entry: BuiltinEntry::Throwing(iterator_helpers::every),
    },
    BuiltinDef {
        category: "Iterator",
        name: "find",
        entry: BuiltinEntry::Throwing(iterator_helpers::find),
    },
    BuiltinDef {
        category: "Iterator",
        name: "includes",
        entry: BuiltinEntry::Throwing(iterator_includes::includes),
    },
    BuiltinDef {
        category: "Iterator",
        name: "helperNext",
        entry: BuiltinEntry::Throwing(iterator_helpers::helper_next),
    },
    BuiltinDef {
        category: "Iterator",
        name: "concat",
        entry: BuiltinEntry::Throwing(iterator_helpers::concat),
    },
    BuiltinDef {
        category: "Iterator",
        name: "helperReturn",
        entry: BuiltinEntry::Throwing(iterator_helpers::helper_return),
    },
    BuiltinDef {
        category: "Reflect",
        name: "ownKeys",
        entry: BuiltinEntry::Throwing(proxy::reflect_own_keys),
    },
    BuiltinDef { category: "Reflect", name: "getPrototypeOf", entry: BuiltinEntry::Throwing(reflect::reflect_get_prototype_of) },
    BuiltinDef { category: "Reflect", name: "isExtensible", entry: BuiltinEntry::Throwing(reflect::reflect_is_extensible) },
    BuiltinDef { category: "Reflect", name: "preventExtensions", entry: BuiltinEntry::Throwing(reflect::reflect_prevent_extensions) },
    BuiltinDef {
        category: "Reflect",
        name: "setPrototypeOf",
        entry: BuiltinEntry::Throwing(proxy::reflect_set_prototype_of),
    },
    BuiltinDef {
        category: "Boolean",
        name: "toString",
        entry: BuiltinEntry::Throwing(boolean::to_string),
    },
    BuiltinDef {
        category: "Boolean",
        name: "valueOf",
        entry: BuiltinEntry::Throwing(boolean::value_of),
    },
];

pub const MAX_BUILTIN_ID: usize = BUILTINS.len() - 1;

/// How many low bits of a builtin's number name it; its realm is above them.
pub(crate) const REALM_SHIFT: u32 = 16;

/// The builtin's place in the table, whatever its realm.
#[inline(always)]
pub(crate) fn local(id: u32) -> usize {
    (id & ((1 << REALM_SHIFT) - 1)) as usize
}

/// The builtin `id` of realm 0, whatever its realm.
#[inline(always)]
pub(crate) fn plain(id: u32) -> u32 {
    id & ((1 << REALM_SHIFT) - 1)
}

fn index_for(id: u32) -> Option<usize> {
    let idx = local(id);
    if idx < BUILTINS.len() {
        Some(idx)
    } else {
        None
    }
}

/// The anonymous functions that Promise machinery hands to script: no name, `length` 1.
pub(crate) fn is_anonymous_function(id: u32) -> bool {
    index_for(id).and_then(|i| BUILTINS.get(i)).is_some_and(|def| {
        matches!((def.category, def.name), ("Proxy", "revoke") | ("Promise", "resolve_fn" | "reject_fn" | "finallyStep" | "passOutcome" | "allResolveElement" | "allSettledFulfilled" | "allSettledRejected" | "anyRejectElement"))
    })
}

/// Whether `id` is `%ThrowTypeError%`, whose `length` and `name` cannot be deleted.
pub(crate) fn is_thrower(id: u32) -> bool {
    resolve("Arguments", "throwTypeError") == Some(plain(id))
}

pub fn name(id: u32) -> &'static str {
    if temporal::owns(id) {
        return temporal::name(id);
    }
    if is_anonymous_function(id) || is_thrower(id) {
        return "";
    }
    index_for(id)
        .and_then(|i| BUILTINS.get(i))
        .map(|b| match (b.category, b.name) {
            ("Iterator", "prototypeIterator") => "[Symbol.iterator]",
            ("Generator", "self") => "[Symbol.asyncIterator]",
            ("Iterator", "prototypeDispose") => "[Symbol.dispose]",
            ("Iterator", "arrayNext" | "stringNext" | "mapNext" | "setNext" | "regExpStringNext") => "next",
            ("Iterator", "prototypeToStringTagGet") => "get [Symbol.toStringTag]",
            ("Iterator", "prototypeToStringTagSet") => "set [Symbol.toStringTag]",
            ("Iterator", "prototypeConstructorGet") => "get constructor",
            ("Iterator", "prototypeConstructorSet") => "set constructor",
            ("Symbol", "species") => "get [Symbol.species]",
            ("Symbol", "toPrimitive") => "[Symbol.toPrimitive]",
            ("Symbol", "description") => "get description",
            ("String", "symbol_iterator") => "[Symbol.iterator]",
            ("Date", "toPrimitive") => "[Symbol.toPrimitive]",
            ("Map" | "Set", "get_size") => "get size",
            ("Object", "protoGet") => "get __proto__",
            ("Object", "protoSet") => "set __proto__",
            ("Number", "primitiveToString") => "toString",
            ("Number", "primitiveValueOf") => "valueOf",
            ("RegExp", "symbol_match") => "[Symbol.match]",
            ("RegExp", "symbol_matchAll") => "[Symbol.matchAll]",
            ("RegExp", "get_global") => "get global",
            ("RegExp", "get_ignoreCase") => "get ignoreCase",
            ("RegExp", "get_multiline") => "get multiline",
            ("RegExp", "get_dotAll") => "get dotAll",
            ("RegExp", "get_unicode") => "get unicode",
            ("RegExp", "get_unicodeSets") => "get unicodeSets",
            ("RegExp", "get_sticky") => "get sticky",
            ("RegExp", "get_hasIndices") => "get hasIndices",
            ("RegExp", "get_source") => "get source",
            ("RegExp", "get_flags") => "get flags",
            ("RegExp", "symbol_replace") => "[Symbol.replace]",
            ("RegExp", "symbol_search") => "[Symbol.search]",
            ("RegExp", "symbol_split") => "[Symbol.split]",
            ("TypedArray", "ta_buffer" | "dv_buffer") => "get buffer",
            ("TypedArray", "ta_byte_length" | "ab_byte_length" | "dv_byte_length") => "get byteLength",
            ("TypedArray", "ta_byte_offset" | "dv_byte_offset") => "get byteOffset",
            ("TypedArray", "ta_length") => "get length",
            ("TypedArray", "ta_to_string_tag") => "get [Symbol.toStringTag]",
            ("TypedArray", "ab_max_byte_length") => "get maxByteLength",
            ("TypedArray", "ab_resizable") => "get resizable",
            ("TypedArray", "ab_detached") => "get detached",
            ("Promise", "resolve_static") => "resolve",
            ("Promise", "reject_static") => "reject",
            _ => b.name,
        })
        .unwrap_or("?")
}

pub fn length(id: u32) -> i32 {
    if temporal::owns(id) {
        return temporal::length(id);
    }
    let Some(b) = get(id) else { return 0 };
    // Arity of each standard builtin (the function's "length"); internal helpers keep 0 or 1.
    match (b.category, b.name) {
        ("Array", "splice" | "slice") => 2,
        ("Array", "copyWithin" | "toSpliced" | "with") => 2,
        ("Array", "pop" | "shift" | "reverse" | "toString" | "toLocaleString" | "values" | "keys" | "entries"
            | "flat" | "toReversed" | "of") => 0,
        ("Array", _) => 1,
        ("Math", "random") => 0,
        ("Math", "min" | "max" | "hypot" | "pow" | "atan2" | "imul") => 2,
        ("Math", _) => 1,
        ("Json", "parse") => 2,
        ("Json", "stringify") => 3,
        ("Json", "rawJSON" | "isRawJSON") => 1,
        ("Json", "wrapperKind") => 1,
        ("Arguments", _) => 0,
        ("Object", "create" | "setPrototypeOf" | "assign" | "hasOwn" | "is" | "getOwnPropertyDescriptor"
            | "defineProperties" | "groupBy" | "__defineGetter__" | "__defineSetter__") => 2,
        ("Object", "defineProperty") => 3,
        ("Object", "toString" | "toLocaleString" | "valueOf" | "requireObjectCoercible") => 0,
        ("Object", _) => 1,
        ("Number", "toLocaleString") => 0,
        ("Number", "valueOf" | "primitiveValueOf") => 0,
        ("Number", _) => 1,
        ("String", "split" | "replace" | "replaceAll" | "slice" | "substring" | "substr") => 2,
        ("String", "trim" | "trimStart" | "trimEnd" | "toLowerCase" | "toUpperCase" | "toLocaleLowerCase" | "toLocaleUpperCase" | "big" | "blink" | "bold"
            | "fixed" | "italics" | "small" | "strike" | "sub" | "sup" | "normalize" | "isWellFormed"
            | "toWellFormed" | "valueOf" | "toString" | "symbol_iterator") => 0,
        ("String", _) => 1,
        ("Error", "toString") => 0,
        ("Type", "Error") => 1,
        ("Error", _) => 1,
        ("RegExp", "compile" | "symbol_replace" | "symbol_split" | "create" | "construct") => 2,
        ("RegExp", "toString" | "get_global" | "get_ignoreCase" | "get_multiline" | "get_dotAll" | "get_unicode"
            | "get_unicodeSets" | "get_sticky" | "get_hasIndices" | "get_source" | "get_flags") => 0,
        ("RegExp", n) if n.starts_with("legacy_get") => 0,
        ("RegExp", _) => 1,
        ("Map", "create" | "keys" | "values" | "entries" | "clear" | "get_size") => 0,
        ("Map", "set" | "groupBy" | "getOrInsert" | "getOrInsertComputed") => 2,
        ("Map", _) => 1,
        ("Set", "create" | "keys" | "values" | "entries" | "clear" | "get_size") => 0,
        ("Set", _) => 1,
        ("WeakMap" | "WeakSet", "create") => 0,
        ("WeakMap", "set" | "getOrInsert" | "getOrInsertComputed") => 2,
        ("WeakMap" | "WeakSet", _) => 1,
        ("Proxy", "create" | "revocable") => 2,
        ("Proxy", "revoke") => 0,
        ("Proxy", _) => 1,
        ("WeakRef", "deref") => 0,
        ("FinalizationRegistry", "register") => 2,
        ("WeakRef" | "FinalizationRegistry", _) => 1,
        ("Date", "create" | "UTC") => 7,
        ("Date", "now" | "toString" | "toISOString" | "toUTCString" | "toGMTString" | "toDateString"
            | "toTimeString" | "toLocaleString" | "toLocaleDateString" | "toLocaleTimeString" | "getTime"
            | "valueOf" | "getYear") => 0,
        ("Date", "setSeconds" | "setUTCSeconds" | "setMonth" | "setUTCMonth") => 2,
        ("Date", "setMinutes" | "setUTCMinutes" | "setFullYear" | "setUTCFullYear") => 3,
        ("Date", "setHours" | "setUTCHours") => 4,
        ("Date", n) if n.starts_with("get") => 0,
        ("Date", _) => 1,
        ("Symbol", "create" | "species" | "description") => 0,
        ("Symbol", "toString" | "valueOf") => 0,
        ("Symbol", _) => 1,
        ("$262", "evalScript" | "detachArrayBuffer") => 1,
        ("$262", _) => 0,
        ("Global", "parseInt") => 2,
        ("Using", "add") => 3,
        ("Using", _) => 1,
        ("Global", _) => 1,
        ("BigInt", "asIntN" | "asUintN") => 2,
        ("BigInt", _) => 0,
        ("Iterator", "toArray" | "constructor" | "concat" | "prototypeIterator" | "prototypeDispose"
            | "prototypeToStringTagGet" | "prototypeConstructorGet" | "arrayNext" | "stringNext" | "mapNext" | "setNext" | "regExpStringNext") => 0,
        ("Iterator", _) => 1,
        ("Reflect", "set" | "apply" | "defineProperty") => 3,
        ("Reflect", "get" | "construct" | "getOwnPropertyDescriptor" | "has" | "deleteProperty"
            | "setPrototypeOf") => 2,
        ("Reflect", "ownKeys" | "getPrototypeOf" | "isExtensible" | "preventExtensions") => 1,
        ("Reflect", _) => 0,
        ("Function", "apply") => 2,
        ("Function", "toString") => 0,
        ("Function", _) => 1,
        ("Generator", "self") => 0,
        ("Generator" | "AsyncGenerator", _) => 1,
        ("Promise", "then") => 2,
        ("Promise", "withResolvers" | "passOutcome") => 0,
        ("Promise", _) => 1,
        ("TypedArray", "Int8Array" | "Uint8Array" | "Uint8ClampedArray" | "Int16Array" | "Uint16Array"
            | "Int32Array" | "Uint32Array" | "Float16Array" | "Float32Array" | "Float64Array" | "BigInt64Array"
            | "BigUint64Array") => 3,
        ("TypedArray", "TypedArrayAbstract" | "ta_buffer" | "ta_byte_length" | "ta_byte_offset" | "ta_length" | "ta_to_string_tag"
            | "ab_byte_length" | "ab_max_byte_length" | "ab_resizable" | "ab_detached" | "dv_buffer" | "dv_byte_length"
            | "dv_byte_offset") => 0,
        ("TypedArray", "ArrayBuffer" | "DataView" | "isView") => 1,
        ("TypedArray", "subarray") => 2,
        ("TypedArray", "values" | "keys" | "entries") => 0,
        ("TypedArray", n) if n.starts_with("setBigInt") || n.starts_with("setInt") || n.starts_with("setUint")
            || n.starts_with("setFloat") => 2,
        ("TypedArray", "getFloat16") => 1,
        ("TypedArray", "setFloat16") => 2,
        ("TypedArray", n) if n.starts_with("getBigInt") || n.starts_with("getInt") || n.starts_with("getUint")
            || n.starts_with("getFloat") => 1,
        ("Type", "String" | "Number" | "Boolean") => 1,
        ("TypedArray", _) => 1,
        ("Host", "timeout") => 2,
        ("Host", _) => 1,
        _ => 0,
    }
}

pub fn category(id: u32) -> &'static str {
    index_for(id)
        .and_then(|i| BUILTINS.get(i))
        .map(|b| b.category)
        .unwrap_or("?")
}

pub fn get(id: u32) -> Option<&'static BuiltinDef> {
    index_for(id).and_then(|i| BUILTINS.get(i))
}

pub fn all() -> &'static [BuiltinDef] {
    BUILTINS
}

pub fn by_category(cat: &str) -> impl Iterator<Item = (u32, &'static BuiltinDef)> {
    BUILTINS
        .iter()
        .enumerate()
        .filter(move |(_, b)| b.category == cat)
        .map(|(i, b)| (i as u32, b))
}

/// `new Function(body)`.
pub(crate) fn function_from_text(body: &str, ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    function_ctor::function_constructor(&[Value::String(JsStr::from(body))], ctx)
}

/// `(0, eval)(text)`.
pub(crate) fn eval_text(text: &str, ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    eval::eval(&[Value::String(JsStr::from(text))], ctx)
}

pub const ARRAY_PUSH_BUILTIN_ID: u32 = 1;

pub fn resolve(category: &str, name: &str) -> Option<u32> {
    type Ids = crate::fast_hash::HashMap<(&'static str, &'static str), u32>;
    static IDS: std::sync::LazyLock<Ids> = std::sync::LazyLock::new(|| {
        let mut ids = Ids::default();
        for (id, builtin) in (0..=u32::MAX).zip(BUILTINS.iter()) {
            // Of two with the same name the first one counts.
            ids.entry((builtin.category, builtin.name)).or_insert(id);
        }
        ids
    });
    IDS.get(&(category, name)).copied()
}

/// Runs a builtin of another realm there.
#[cold]
fn dispatch_abroad(id: u32, args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let from = ctx.heap.enter_realm(id >> REALM_SHIFT);
    let result = dispatch(id, args, ctx);
    ctx.heap.enter_realm(from);
    result
}

pub fn dispatch(id: u32, args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    if id >> REALM_SHIFT != ctx.heap.realm.number {
        // Calling a proxy is no function's own code: it stays in the realm of the caller.
        if category(id) != "Proxy" || name(id) != "applyCall" {
            return dispatch_abroad(id, args, ctx);
        }
    }
    let result = dispatch_unchecked(id, args, ctx);
    if let Some(message) = crate::runtime::js_str::take_refusal() {
        return Err(BuiltinError::Throw(error::range_error(&[Value::String(JsStr::from(message))], ctx.heap)));
    }
    result
}

fn dispatch_unchecked(id: u32, args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    if temporal::owns(id) {
        return temporal::dispatch(id, args, ctx);
    }
    let idx = match index_for(id) {
        Some(i) => i,
        None => {
            return Err(BuiltinError::Throw(Value::String(
                JsStr::from("invalid builtin id".to_string(),
            ))));
        }
    };
    if traits(id) & COERCIBLE != 0
        && matches!(args.first(), None | Some(Value::Undefined | Value::Null))
        && !(matches!(BUILTINS[idx].name, "hasOwnProperty" | "propertyIsEnumerable") && args.get(1).is_some_and(native_call::is_object))
    {
        let message = Value::String(JsStr::from("Cannot convert undefined or null to object".to_string()));
        return Err(BuiltinError::Throw(error::type_error(&[message], ctx.heap)));
    }
    if let Some(strange) = args.iter().find(|arg| matches!(arg, Value::BigInt(_) | Value::Symbol(_)))
        && BUILTINS[idx].category == "Math"
        && !matches!(BUILTINS[idx].name, "random" | "sumPrecise")
    {
        let kind = if matches!(strange, Value::BigInt(_)) { "BigInt" } else { "Symbol" };
        let message = JsStr::from(format!("Cannot convert a {kind} value to a number"));
        return Err(BuiltinError::Throw(error::type_error(&[Value::String(message)], ctx.heap)));
    }
    let args = match generic::route(idx, args, ctx) {
        generic::Route::Native(args) => args,
        generic::Route::Generic(call) => return Err(call),
    };
    if let Some(refused) = array_frozen::refusal(idx, args, ctx) {
        return Err(refused);
    }
    if let Some(result) = array_generic::call(idx, args, ctx) {
        return result;
    }
    if crate::vm::profile::enabled() {
        let started = std::time::Instant::now();
        let result = BUILTINS[idx].entry.call(args, ctx);
        crate::vm::profile::builtin_time(&format!("{}.{}", BUILTINS[idx].category, BUILTINS[idx].name), started.elapsed().as_nanos());
        return result;
    }
    BUILTINS[idx].entry.call(args, ctx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Heap;

    #[test]
    fn standard_builtin_lengths() {
        let len = |category: &str, name: &str| length(resolve(category, name).unwrap());
        assert_eq!(len("Array", "from"), 1);
        assert_eq!(len("Math", "max"), 2);
        assert_eq!(len("Object", "defineProperty"), 3);
        assert_eq!(len("Date", "setHours"), 4);
        assert_eq!(len("Reflect", "apply"), 3);
    }

    #[test]
    fn builtin_ids_cover_the_entire_registry_without_wrapping() {
        for (index, definition) in all().iter().enumerate() {
            let id = resolve(definition.category, definition.name).unwrap();
            assert_eq!(id as usize, index);
            assert_eq!(category(id), definition.category);
            assert_eq!(get(id).unwrap().name, definition.name);
        }
        assert!(MAX_BUILTIN_ID > 255, "ids past one byte stay reachable");
        assert!(by_category("TypedArray").any(|(id, def)| id > 255 && def.name == "isView"));
    }

    #[test]
    fn a_number_key_is_its_javascript_string() {
        assert_eq!(to_prop_key(&Value::Number(1e21)), "1e+21");
        assert_eq!(to_prop_key(&Value::Number(-0.0)), "0");
        assert_eq!(to_prop_key(&Value::Number(0.5)), "0.5");
    }

    #[test]
    fn dispatch_regexp_escape() {
        let mut heap = Heap::new();
        let mut ctx = BuiltinContext { heap: &mut heap, program: None };
        let args = [crate::runtime::Value::String(JsStr::from(".".to_string()))];
        let id = resolve("RegExp", "escape").expect("RegExp.escape");
        let r = dispatch(id, &args, &mut ctx);
        assert!(r.is_ok(), "dispatch failed: {:?}", r);
        let v = r.unwrap();
        let expected = crate::runtime::Value::String(JsStr::from("\\.".to_string()));
        assert_eq!(v, expected, "RegExp.escape(\".\") should return \"\\.\"");
    }

    #[test]
    fn resolve_known_builtins() {
        assert_eq!(resolve("Host", "print"), Some(0));
        assert_eq!(resolve("Array", "push"), Some(1));
        assert!(resolve("Math", "floor").is_some());
        assert!(resolve("Json", "parse").is_some());
        assert!(resolve("Object", "preventExtensions").is_some());
        assert!(resolve("Object", "setPrototypeOf").is_some());
        assert!(resolve("String", "fromCharCode").is_some());
        assert!(resolve("String", "match").is_some());
        assert!(resolve("String", "search").is_some());
        assert!(resolve("String", "replace").is_some());
        assert!(resolve("Date", "now").is_some());
        assert!(resolve("Global", "Function").is_some());
        assert_eq!(resolve("Unknown", "foo"), None);
    }

    #[test]
    fn function_builtin_resolve() {
        let id = resolve("Global", "Function").expect("Function");
        assert_eq!(name(id), "Function");
    }

    #[test]
    fn strict_eq_bigint() {
        use crate::runtime::Value;
        assert!(strict_eq(
            &Value::BigInt("1".to_string().into()),
            &Value::BigInt("1".to_string().into())
        ));
        assert!(!strict_eq(
            &Value::BigInt("1".to_string().into()),
            &Value::BigInt("2".to_string().into())
        ));
        assert!(!strict_eq(&Value::BigInt("1".to_string().into()), &Value::Int(1)));
    }
}

/// Whether builtin `id` creates an error object (or captures one's stack), so
/// the interpreter records the call site's frames before running it.
pub fn is_error_builtin(id: u32) -> bool {
    traits(id) & ERROR != 0
}

/// Makes an error, whose stack trace the caller notes first.
pub(crate) const ERROR: u8 = 1;
/// Reads the scope of its caller.
pub(crate) const READS_SCOPE: u8 = 2;
/// Works on the primitive of a wrapper: strings, or numbers and booleans.
pub(crate) const UNWRAPS_TEXT: u8 = 4;
pub(crate) const UNWRAPS_NUMBER: u8 = 8;
pub(crate) const FUNCTION_CALL: u8 = 16;
pub(crate) const FUNCTION_APPLY: u8 = 32;
/// Starts a nested run of the interpreter.
pub(crate) const NESTS: u8 = 64;
/// Throws a TypeError when its first argument, or receiver, is undefined or null.
pub(crate) const COERCIBLE: u8 = 128;

/// What the callers of builtin `id` have to know of it, as bits.
#[inline]
pub(crate) fn traits(id: u32) -> u8 {
    static TRAITS: std::sync::LazyLock<Vec<u8>> = std::sync::LazyLock::new(|| {
        BUILTINS
            .iter()
            .map(|def| match (def.category, def.name) {
                ("Type", "Error")
                | ("Error", "ReferenceError" | "TypeError" | "RangeError" | "SyntaxError" | "URIError" | "EvalError" | "AggregateError" | "captureStackTrace") => ERROR,
                ("Global", "eval") => READS_SCOPE | NESTS,
                ("Function", "call") => FUNCTION_CALL,
                ("Function", "apply") => FUNCTION_APPLY,
                ("String", "match" | "matchAll" | "search" | "replace" | "replaceAll" | "split") => 0,
                ("String", _) => UNWRAPS_TEXT,
                ("Number", _) => UNWRAPS_NUMBER,
                (
                    "Object",
                    "keys" | "values" | "entries" | "getOwnPropertyNames" | "getOwnPropertyDescriptor" | "getOwnPropertyDescriptors" | "getOwnPropertySymbols"
                    | "getPrototypeOf" | "setPrototypeOf" | "hasOwn" | "hasOwnProperty" | "propertyIsEnumerable" | "valueOf" | "protoGet" | "protoSet" | "toLocaleString",
                ) => COERCIBLE,
                _ => 0,
            })
            .collect()
    });
    TRAITS.get(local(id)).copied().unwrap_or(0)
}
