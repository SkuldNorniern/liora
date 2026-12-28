//! `String.prototype.match`, `matchAll`, `search`, `replace`, `replaceAll` and `split`: an object
//! argument may bring its own `Symbol.match` and the like, which decides everything; anything else
//! converts and takes the string route.
use super::native_call::{self, Hint, NativeStep, Turns, is_object, needs_to_primitive, to_primitive_then};
use super::string_args::{self, Arg, Method};
use super::{BuiltinContext, BuiltinError, error, is_callable_value, is_truthy};
use crate::runtime::{Heap, JsStr, Value};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Hook {
    Match,
    MatchAll,
    Search,
    Replace,
    ReplaceAll,
    Split,
}

impl Hook {
    fn symbol(self) -> &'static str {
        match self {
            Self::Match => "Symbol.match",
            Self::MatchAll => "Symbol.matchAll",
            Self::Search => "Symbol.search",
            Self::Replace | Self::ReplaceAll => "Symbol.replace",
            Self::Split => "Symbol.split",
        }
    }

    fn checks_flags(self) -> bool {
        matches!(self, Self::MatchAll | Self::ReplaceAll)
    }

    fn name(self) -> &'static str {
        match self {
            Self::Match => "match",
            Self::MatchAll => "matchAll",
            Self::Search => "search",
            Self::Replace => "replace",
            Self::ReplaceAll => "replaceAll",
            Self::Split => "split",
        }
    }

    /// What the hook receives besides the string.
    fn extra(self, args: &[Value]) -> Vec<Value> {
        let at = |index: usize| args.get(index).cloned().unwrap_or(Value::Undefined);
        match self {
            Self::Match | Self::MatchAll | Self::Search => Vec::new(),
            Self::Replace | Self::ReplaceAll => vec![at(2)],
            Self::Split => vec![at(2)],
        }
    }
}

fn thrown(message: String, heap: &mut Heap) -> Value {
    error::type_error(&[Value::String(JsStr::from(message))], heap)
}

fn throw(message: String, heap: &mut Heap) -> NativeStep {
    NativeStep::Throw(thrown(message, heap))
}

pub fn call(hook: Hook, args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let this = args.first().cloned().unwrap_or(Value::Undefined);
    if matches!(this, Value::Undefined | Value::Null) {
        let message = format!("String.prototype.{} called on null or undefined", hook.name());
        return Err(BuiltinError::Throw(thrown(message, ctx.heap)));
    }
    if let Some(text) = replaced_plainly(hook, args) {
        return Ok(text);
    }
    if let Some(Value::Object(id)) = args.get(1)
        && let Some(found) = plain_hook(hook, *id, ctx.heap)
    {
        let mut hook_args = vec![this];
        hook_args.extend(hook.extra(args));
        return super::string::call_hook(found, Value::Object(*id), hook_args, ctx);
    }
    let step = match args.get(1) {
        Some(arg) if is_object(arg) => Box::new(Machine { hook, args: args.to_vec(), stage: Stage::Method }).start(ctx.heap),
        _ => coerce(hook, args.to_vec(), ctx.heap),
    };
    native_call::run(step, ctx.heap)
}

/// The result of replacing text by text, when the replacement refers to nothing in the match.
fn replaced_plainly(hook: Hook, args: &[Value]) -> Option<Value> {
    let [Value::String(text), Value::String(from), Value::String(to), ..] = args else { return None };
    if hook != Hook::Replace || to.contains('$') || text.has_lone() || from.has_lone() || to.has_lone() {
        return None;
    }
    let Some(at) = text.find(&**from) else { return Some(args[0].clone()) };
    let mut out = String::with_capacity(text.len() - from.len() + to.len());
    out.push_str(&text[..at]);
    out.push_str(to);
    out.push_str(&text[at + from.len()..]);
    Some(Value::String(JsStr::from(out)))
}

/// The method `Symbol.<hook>` of a RegExp object that nothing but the engine has touched.
fn plain_hook(hook: Hook, id: usize, heap: &mut Heap) -> Option<Value> {
    if !super::regexp_ops::is_regexp_object(&Value::Object(id), heap) || heap.own_property_total(id) != 3 {
        return None;
    }
    if hook.checks_flags() && super::regexp_ops::lacks_global(id, heap) {
        return None;
    }
    let method = heap.get_prop(id, hook.symbol());
    matches!(method, Value::Builtin(_)).then_some(method)
}

fn coerce(hook: Hook, mut args: Vec<Value>, heap: &mut Heap) -> NativeStep {
    match hook {
        Hook::Match | Hook::Search | Hook::MatchAll => {
            args.truncate(2);
            string_args::begin(Method::Stepping(if hook == Hook::MatchAll { match_all_text } else if hook == Hook::Match { match_text } else { search_text }), &[Arg::OptionalText], true, args, heap)
        }
        Hook::Replace | Hook::ReplaceAll => {
            args.resize(3, Value::Undefined);
            string_args::begin(Method::Stepping(if hook == Hook::Replace { replace_text } else { replace_all_text }), &[Arg::Text, Arg::ReplaceValue], true, args, heap)
        }
        Hook::Split => {
            args.resize(3, Value::Undefined);
            args.swap(1, 2);
            string_args::begin(Method::Stepping(split_text), &[Arg::Uint32, Arg::OptionalText], true, args, heap)
        }
    }
}

fn pattern_of(args: &[Value]) -> Value {
    args.get(1).cloned().unwrap_or(Value::Undefined)
}

fn through(hook: Hook, args: &[Value], flags: &str, heap: &mut Heap) -> NativeStep {
    let rx = match super::regexp_ops::regexp_of(&pattern_of(args), flags, heap) {
        Ok(rx) => rx,
        Err(BuiltinError::Throw(thrown)) => return NativeStep::Throw(thrown),
        Err(_) => return NativeStep::Done(Value::Undefined),
    };
    Box::new(Machine { hook, args: vec![args[0].clone(), rx], stage: Stage::Invoked }).invoke_on(heap)
}

fn match_text(args: &[Value], heap: &mut Heap) -> NativeStep {
    through(Hook::Match, args, "", heap)
}

fn search_text(args: &[Value], heap: &mut Heap) -> NativeStep {
    through(Hook::Search, args, "", heap)
}

fn match_all_text(args: &[Value], heap: &mut Heap) -> NativeStep {
    through(Hook::MatchAll, args, "g", heap)
}

fn replace_text(args: &[Value], heap: &mut Heap) -> NativeStep {
    super::regexp_ops::replace_step(&args[0], &args[1], &args[2], false, heap)
}

fn replace_all_text(args: &[Value], heap: &mut Heap) -> NativeStep {
    super::regexp_ops::replace_step(&args[0], &args[1], &args[2], true, heap)
}

fn split_text(args: &[Value], heap: &mut Heap) -> NativeStep {
    let limit = match &args[1] {
        Value::Number(n) => *n as usize,
        _ => u32::MAX as usize,
    };
    NativeStep::Done(super::string::split_impl(&args[0], args.get(2), limit, heap))
}

#[derive(Clone, Copy)]
enum Stage {
    IsRegExp,
    Flags,
    FlagsText,
    Method,
    Invoked,
}

/// An object argument whose `Symbol.*` method is being looked for.
struct Machine {
    hook: Hook,
    args: Vec<Value>,
    stage: Stage,
}

impl Machine {
    fn target(&self) -> Value {
        self.args[1].clone()
    }

    fn start(self: Box<Self>, heap: &mut Heap) -> NativeStep {
        if self.hook.checks_flags() {
            self.read("Symbol.match", Stage::IsRegExp, heap)
        } else {
            { let key = self.hook.symbol(); self.read(key, Stage::Method, heap) }
        }
    }

    fn read(mut self: Box<Self>, key: &str, stage: Stage, heap: &mut Heap) -> NativeStep {
        let target = self.target();
        self.stage = stage;
        if let Some(getter) = native_call::getter_of(&target, key, heap) {
            return NativeStep::Repeat { callee: getter, this_arg: target, args: Vec::new(), then: self };
        }
        let value = crate::vm::props::resolve_get_prop(&target, key, None, heap);
        self.arrived(value, heap)
    }

    fn arrived(mut self: Box<Self>, value: Value, heap: &mut Heap) -> NativeStep {
        match self.stage {
            Stage::IsRegExp => {
                let regexp = match value {
                    Value::Undefined => super::regexp_ops::is_regexp_object(&self.target(), heap),
                    other => is_truthy(&other),
                };
                if regexp { self.read("flags", Stage::Flags, heap) } else { { let key = self.hook.symbol(); self.read(key, Stage::Method, heap) } }
            }
            Stage::Flags => {
                if matches!(value, Value::Undefined | Value::Null) {
                    return throw(format!("String.prototype.{} called with a RegExp that has no flags", self.hook.name()), heap);
                }
                if is_object(&value) && needs_to_primitive(&value, heap) {
                    self.stage = Stage::FlagsText;
                    return to_primitive_then(value, Hint::String, heap, self);
                }
                self.flags_text(value, heap)
            }
            Stage::FlagsText => self.flags_text(value, heap),
            Stage::Invoked => {
                if !is_callable_value(&value, heap) {
                    return throw(format!("Symbol method of the RegExp made by String.prototype.{} is not a function", self.hook.name()), heap);
                }
                let args = vec![self.args[0].clone()];
                NativeStep::Repeat { callee: value, this_arg: self.target(), args, then: Box::new(Identity) }
            }
            Stage::Method => match value {
                Value::Undefined | Value::Null => {
                    let args = std::mem::take(&mut self.args);
                    coerce(self.hook, args, heap)
                }
                Value::Object(id) if heap.is_html_dda_object(id) => NativeStep::Done(Value::Null),
                method if is_callable_value(&method, heap) => {
                    let mut hook_args = vec![self.args[0].clone()];
                    hook_args.extend(self.hook.extra(&self.args));
                    NativeStep::Repeat { callee: method, this_arg: self.target(), args: hook_args, then: Box::new(Identity) }
                }
                _ => throw(format!("Symbol method of the argument to String.prototype.{} is not a function", self.hook.name()), heap),
            },
        }
    }

    fn flags_text(self: Box<Self>, flags: Value, heap: &mut Heap) -> NativeStep {
        if matches!(flags, Value::Symbol(_)) {
            return throw("Cannot convert a Symbol value to a string".into(), heap);
        }
        if !flags.to_string().contains('g') {
            return throw(format!("String.prototype.{} must be called with a global RegExp", self.hook.name()), heap);
        }
        { let key = self.hook.symbol(); self.read(key, Stage::Method, heap) }
    }

    /// Calls the method `Symbol.<hook>` that `args[1]`, a RegExp made here, has.
    fn invoke_on(self: Box<Self>, heap: &mut Heap) -> NativeStep {
        let key = self.hook.symbol();
        self.read(key, Stage::Invoked, heap)
    }
}

impl Turns for Machine {
    fn turn(self: Box<Self>, result: Value, heap: &mut Heap) -> NativeStep {
        self.arrived(result, heap)
    }

    fn held(&self, out: &mut Vec<Value>) -> bool {
        out.extend(self.args.iter().cloned());
        true
    }
}

struct Identity;

impl Turns for Identity {
    fn turn(self: Box<Self>, result: Value, _heap: &mut Heap) -> NativeStep {
        NativeStep::Done(result)
    }

    fn held(&self, _out: &mut Vec<Value>) -> bool {
        true
    }
}

pub fn match_(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    call(Hook::Match, args, ctx)
}

pub fn match_all(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    call(Hook::MatchAll, args, ctx)
}

pub fn search(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    call(Hook::Search, args, ctx)
}

pub fn replace(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    call(Hook::Replace, args, ctx)
}

pub fn replace_all(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    call(Hook::ReplaceAll, args, ctx)
}

pub fn split(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    call(Hook::Split, args, ctx)
}

#[cfg(test)]
mod tests {
    use crate::realm::probe::run;

    fn same(body: &str, expected: &str) {
        assert_eq!(run(body).0, expected);
    }

    #[test]
    fn an_object_argument_decides_through_its_symbol_method() {
        same("return ['a-b'.split({ [Symbol.split](s, l) { return [s, l]; } }, 3), 'abc'.replace({ [Symbol.replace](s, r) { return s + r; } }, 'x')];", "a-b,3,abcx");
        same("return 'abc'.match({ get [Symbol.match]() { return (s) => s + '!'; } });", "abc!");
    }

    #[test]
    fn strings_take_the_string_route() {
        same("return ['a1b1c'.replaceAll('1', '-'), 'a1b1c'.split('1', 2), 'a1b1c'.search('1')];", "a-b-c,a,b,1");
        same("return ['aab'.replace('a', ''), 'éab'.replace('ab', 'ü'), 'ab'.replace('', 'x'), 'ab'.replace('c', 'x'), 'ab'.replace('b', '[$&]')];", "ab,éü,xab,ab,a[b]");
        same("try { 'a'.replaceAll(/a/, 'b'); } catch (e) { return e instanceof TypeError; }", "true");
        same("try { String.prototype.split.call(undefined, ','); } catch (e) { return e instanceof TypeError; }", "true");
    }

    #[test]
    fn split_converts_the_limit_before_the_separator() {
        same("const log = []; 'abc'.split({ toString() { log.push('separator'); return 'b'; } }, { valueOf() { log.push('limit'); return 1; } }); return log;", "limit,separator");
    }

    #[test]
    fn the_regexp_made_for_a_string_is_asked_for_its_method() {
        same("const found = RegExp.prototype[Symbol.match]; RegExp.prototype[Symbol.match] = function (s) { return 'custom ' + s; }; try { return 'abc'.match('b'); } finally { RegExp.prototype[Symbol.match] = found; }", "custom abc");
    }
}
