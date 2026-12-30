//! The receiver and arguments of the `String.prototype` methods, converted in the order the
//! specification asks: `this` first, then each argument by what the method does with it.
use super::native_call::{self, Hint, NativeStep, Turns, is_object, needs_to_primitive, to_primitive_then};
use super::{BuiltinContext, BuiltinError, BuiltinFn, ThrowingBuiltinFn, error, to_number};
use crate::runtime::{Heap, JsStr, Value};

/// What a method does with one of its arguments.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Arg {
    /// `ToString`.
    Text,
    /// `ToIntegerOrInfinity`; `undefined` stays for the method to default.
    Integer,
    /// `ToNumber`; `undefined` stays.
    Number,
    /// `ToLength`; `undefined` stays.
    Length,
    /// `IsRegExp` throws, then `ToString`.
    Pattern,
    /// `ToString`, except that `undefined` stays.
    OptionalText,
    /// `ToUint32`; `undefined` stays.
    Uint32,
    /// A function stays; anything else is `ToString`.
    ReplaceValue,
    /// Added behind the arguments: `ToLength` of the `lastIndex` of the first one.
    LastIndex,
    /// An object, or a `TypeError`; the value stays.
    Object,
    /// A RegExp object, or a `TypeError`; the value stays.
    Regexp,
    /// `ToString` for this argument and every one after it.
    TextRest,
    /// `ToNumber` for this argument and every one after it.
    NumberRest,
    /// `ToIndex`; `undefined` is 0.
    Index,
    /// `ToBigInt`.
    BigInt,
}

/// The method to run once its arguments are converted.
#[derive(Clone, Copy)]
pub enum Method {
    Plain(BuiltinFn),
    Throwing(ThrowingBuiltinFn),
    /// May ask for script calls itself.
    Stepping(fn(&[Value], &mut Heap) -> NativeStep),
}

impl Arg {
    fn repeats(self) -> bool {
        matches!(self, Self::TextRest | Self::NumberRest)
    }

    fn text(self) -> bool {
        matches!(self, Self::Text | Self::Pattern | Self::OptionalText | Self::TextRest | Self::ReplaceValue)
    }
}

fn plain(value: &Value) -> bool {
    matches!(value, Value::Undefined | Value::Null | Value::Bool(_) | Value::Int(_) | Value::Number(_) | Value::String(_))
}

fn run_method(method: Method, args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    match method {
        Method::Plain(f) => Ok(f(args, ctx.heap)),
        Method::Throwing(f) => f(args, ctx),
        Method::Stepping(f) => native_call::run(f(args, ctx.heap), ctx.heap),
    }
}

pub fn begin(method: Method, kinds: &'static [Arg], this: bool, args: Vec<Value>, heap: &mut Heap) -> NativeStep {
    Box::new(Coercing { args, kinds, this, at: 0, method, stage: Stage::Primitive }).advance(heap)
}

pub fn call(method: Method, kinds: &'static [Arg], this: bool, args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let offset = usize::from(this);
    let counted = if kinds.last().is_some_and(|kind| kind.repeats()) { args.len() } else { args.len().min(kinds.len() + offset) };
    let heap: &Heap = ctx.heap;
    let ready = |index: usize, value: &Value| {
        if this && index == 0 {
            return matches!(value, Value::String(_));
        }
        match kinds.get(index - offset).or(kinds.last()) {
            Some(Arg::Object | Arg::Regexp) => matches!(value, Value::Object(_)),
            Some(Arg::ReplaceValue) => plain(value) || super::is_callable_value(value, heap),
            Some(Arg::BigInt) => matches!(value, Value::BigInt(_)),
            Some(Arg::Uint32) => matches!(value, Value::Undefined) || matches!(value, Value::Int(n) if *n >= 0),
            Some(Arg::Index) => matches!(value, Value::Int(n) if *n >= 0),
            _ => plain(value),
        }
    };
    let settled = !kinds.last().is_some_and(|kind| *kind == Arg::LastIndex)
        || matches!(args.first(), Some(Value::Object(id)) if plain(&heap.get_prop(*id, "lastIndex")));
    if settled && args[..counted].iter().enumerate().all(|(index, value)| ready(index, value)) && !(this && args.is_empty()) {
        return run_method(method, args, ctx);
    }
    let mut args = args.to_vec();
    if this && args.is_empty() {
        args.push(Value::Undefined);
    }
    if kinds.last() == Some(&Arg::LastIndex) {
        args.resize(kinds.len(), Value::Undefined);
    }
    let step = Box::new(Coercing { args, kinds, this, at: 0, method, stage: Stage::Primitive }).advance(ctx.heap);
    native_call::run(step, ctx.heap)
}

#[derive(Clone, Copy)]
enum Stage {
    Primitive,
    Matcher,
}

struct Coercing {
    args: Vec<Value>,
    kinds: &'static [Arg],
    this: bool,
    at: usize,
    method: Method,
    stage: Stage,
}

fn throw(message: &str, heap: &mut Heap) -> NativeStep {
    NativeStep::Throw(error::type_error(&[Value::String(JsStr::from(message.to_string()))], heap))
}

fn integer(value: f64) -> Value {
    let value = if value.is_nan() { 0.0 } else { value.trunc() };
    if value.abs() < 2147483648.0 { Value::Int(value as i32) } else { Value::Number(value) }
}

impl Coercing {
    fn kind(&self) -> Arg {
        if self.this && self.at == 0 {
            return Arg::Text;
        }
        let slot = self.at - usize::from(self.this);
        self.kinds[slot.min(self.kinds.len() - 1)]
    }

    fn end(&self) -> usize {
        if self.kinds.last().is_some_and(|kind| kind.repeats()) { self.args.len() } else { self.args.len().min(self.kinds.len() + usize::from(self.this)) }
    }

    fn advance(mut self: Box<Self>, heap: &mut Heap) -> NativeStep {
        let last = self.end();
        while self.at < last {
            let value = self.args[self.at].clone();
            let kind = self.kind();
            if self.this && self.at == 0 && matches!(value, Value::Undefined | Value::Null) {
                return throw("String.prototype method called on null or undefined", heap);
            }
            if kind == Arg::Object && !is_object(&value) || kind == Arg::Regexp && !super::regexp_ops::is_regexp_object(&value, heap) {
                return throw("Method called on an incompatible receiver", heap);
            }
            if matches!(kind, Arg::Object | Arg::Regexp) {
                self.at += 1;
                continue;
            }
            let value = if kind == Arg::LastIndex {
                match &self.args[0] {
                    Value::Object(id) => heap.get_prop(*id, "lastIndex"),
                    _ => Value::Undefined,
                }
            } else {
                value
            };
            if kind == Arg::Pattern && is_object(&value) {
                let getter = native_call::getter_of(&value, "Symbol.match", heap);
                if let Some(getter) = getter {
                    self.stage = Stage::Matcher;
                    return NativeStep::Repeat { callee: getter, this_arg: value, args: Vec::new(), then: self };
                }
                let matcher = crate::vm::props::resolve_get_prop(&value, "Symbol.match", None, heap);
                if let Some(step) = self.matched(&value, matcher, heap) {
                    return step;
                }
            }
            if kind == Arg::ReplaceValue && super::is_callable_value(&value, heap) {
                self.at += 1;
                continue;
            }
            if is_object(&value) && needs_to_primitive(&value, heap) {
                self.stage = Stage::Primitive;
                let hint = if kind.text() { Hint::String } else { Hint::Number };
                return to_primitive_then(value, hint, heap, self);
            }
            if let Err(thrown) = self.store(value, heap) {
                return NativeStep::Throw(thrown);
            }
        }
        match self.method {
            Method::Plain(f) => NativeStep::Done(f(&self.args, heap)),
            Method::Throwing(f) => native_call::finish_with(f, &self.args, heap),
            Method::Stepping(f) => f(&self.args, heap),
        }
    }

    fn matched(&self, value: &Value, matcher: Value, heap: &mut Heap) -> Option<NativeStep> {
        let regexp = match matcher {
            Value::Undefined => super::regexp_ops::is_regexp_object(value, heap),
            other => super::is_truthy(&other),
        };
        regexp.then(|| throw("First argument must not be a regular expression", heap))
    }

    fn store(&mut self, primitive: Value, heap: &mut Heap) -> Result<(), Value> {
        let kind = self.kind();
        let given = matches!(self.args[self.at], Value::Undefined);
        let converted = match (kind, primitive) {
            (Arg::LastIndex, Value::Symbol(_) | Value::BigInt(_)) => return Err(thrown("Cannot convert a Symbol or BigInt value to a number", heap)),
            (Arg::LastIndex, other) => {
                let n = to_number(&other);
                Value::Number(if n.is_nan() { 0.0 } else { n.trunc().clamp(0.0, 9007199254740991.0) })
            }
            (Arg::OptionalText, Value::Undefined) if given => Value::Undefined,
            (kind, Value::Symbol(_)) if kind.text() => return Err(thrown("Cannot convert a Symbol value to a string", heap)),
            (kind, Value::BigInt(digits)) if kind.text() => Value::String(JsStr::from(digits.to_string())),
            (kind, text @ Value::String(_)) if kind.text() => text,
            (kind, other) if kind.text() => Value::String(JsStr::from(other.to_string())),
            (Arg::BigInt, other) => super::stubs::to_bigint_primitive(other, heap)?,
            (Arg::Index, Value::Symbol(_) | Value::BigInt(_)) => return Err(thrown("Cannot convert a Symbol or BigInt value to a number", heap)),
            (Arg::Index, other) => {
                let n = to_number(&other);
                let n = if n.is_nan() { 0.0 } else { n.trunc() };
                if !(0.0..=9007199254740991.0).contains(&n) {
                    return Err(error::range_error(&[Value::String(JsStr::from("invalid index".to_string()))], heap));
                }
                Value::Number(n)
            }
            (_, Value::Symbol(_) | Value::BigInt(_)) => return Err(thrown("Cannot convert a Symbol or BigInt value to a number", heap)),
            (_, Value::Undefined) if given => Value::Undefined,
            (Arg::Integer, other) => integer(to_number(&other)),
            (Arg::Uint32, other) => {
                let n = to_number(&other);
                let n = if n.is_finite() { n.trunc().rem_euclid(4294967296.0) } else { 0.0 };
                Value::Number(n)
            }
            (Arg::Length, other) => {
                let n = to_number(&other);
                let n = if n.is_nan() { 0.0 } else { n.trunc().clamp(0.0, 9007199254740991.0) };
                integer(n)
            }
            (_, other) => Value::Number(to_number(&other)),
        };
        self.args[self.at] = converted;
        self.at += 1;
        Ok(())
    }
}

fn thrown(message: &str, heap: &mut Heap) -> Value {
    error::type_error(&[Value::String(JsStr::from(message.to_string()))], heap)
}

impl Turns for Coercing {
    fn turn(mut self: Box<Self>, result: Value, heap: &mut Heap) -> NativeStep {
        match self.stage {
            Stage::Matcher => {
                let value = self.args[self.at].clone();
                if let Some(step) = self.matched(&value, result, heap) {
                    return step;
                }
                self.stage = Stage::Primitive;
                if is_object(&value) && needs_to_primitive(&value, heap) {
                    return to_primitive_then(value, Hint::String, heap, self);
                }
                match self.store(value, heap) {
                    Ok(()) => self.advance(heap),
                    Err(thrown) => NativeStep::Throw(thrown),
                }
            }
            Stage::Primitive => match self.store(result, heap) {
                Ok(()) => self.advance(heap),
                Err(thrown) => NativeStep::Throw(thrown),
            },
        }
    }

    fn held(&self, out: &mut Vec<Value>) -> bool {
        out.extend(self.args.iter().cloned());
        true
    }
}

#[cfg(test)]
mod tests {
    use crate::realm::probe::run;

    fn same(body: &str, expected: &str) {
        assert_eq!(run(body).0, expected);
    }

    #[test]
    fn receiver_and_arguments_convert_in_order() {
        same("const log = []; const o = (n) => ({ toString() { log.push(n); return 'a'; } }); String.prototype.indexOf.call(o(1), o(2), { valueOf() { log.push(3); return 0; } }); return log;", "1,2,3");
        same("const log = []; 'abc'.padStart({ valueOf() { log.push('length'); return 5; } }, { toString() { log.push('fill'); return '-'; } }); return log;", "length,fill");
    }

    #[test]
    fn bad_receivers_and_arguments_throw() {
        same("try { String.prototype.trim.call(null); } catch (e) { return e instanceof TypeError; }", "true");
        same("try { 'a'.indexOf(Symbol()); } catch (e) { return e instanceof TypeError; }", "true");
        same("try { 'a'.at(1n); } catch (e) { return e instanceof TypeError; }", "true");
        same("try { 'a'.includes(/a/); } catch (e) { return e instanceof TypeError; }", "true");
        same("const re = /a/; re[Symbol.match] = false; return 'a'.includes(re);", "false");
    }

    #[test]
    fn getters_on_the_receiver_run() {
        same("let n = 0; const o = { get toString() { n++; return () => ' x '; } }; return [String.prototype.trim.call(o), n];", "x,1");
    }
}
