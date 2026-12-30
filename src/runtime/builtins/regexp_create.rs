//! `RegExp(pattern, flags)`, `new RegExp(pattern, flags)` and `RegExp.prototype.compile`: where
//! the pattern and flags come from when the pattern is a RegExp or something that looks like one.
use super::native_call::{self, NativeStep, Turns, is_object};
use super::regexp_ops;
use super::string_args::{self, Arg, Method};
use super::{BuiltinContext, BuiltinError, error, is_truthy};
use crate::runtime::{Heap, JsStr, Value};

#[derive(Clone, Copy)]
enum Stage {
    Matcher,
    Constructor,
    Source,
    Flags,
}

struct Resolving {
    /// The pattern argument as it was given.
    original: Value,
    /// The pattern, the flags and, for `compile`, the RegExp to change.
    args: Vec<Value>,
    without_new: bool,
    compiling: bool,
    stage: Stage,
    pattern_is_regexp: bool,
}

fn absent(value: Option<&Value>) -> bool {
    value.is_none_or(|value| matches!(value, Value::Undefined))
}

pub fn create(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let without_new = !std::mem::take(&mut ctx.heap.constructing_builtin);
    let pattern = args.first().cloned().unwrap_or(Value::Undefined);
    let flags = args.get(1).cloned().unwrap_or(Value::Undefined);
    if !is_object(&pattern) && !is_object(&flags) && !matches!(flags, Value::Symbol(_)) && !matches!(pattern, Value::Symbol(_)) {
        return regexp_ops::construct_from(of_value(&pattern), of_value(&flags).to_string(), ctx.heap);
    }
    start(Resolving { original: pattern.clone(), args: vec![pattern, flags], without_new, compiling: false, stage: Stage::Matcher, pattern_is_regexp: false }, ctx)
}

pub fn compile(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let this = args.first().cloned().unwrap_or(Value::Undefined);
    let Value::Object(target) = this else {
        return Err(regexp_ops::type_error(ctx.heap, "RegExp.prototype.compile called on incompatible receiver"));
    };
    if !regexp_ops::is_regexp_object(&this, ctx.heap) || ctx.heap.get_proto(target) != ctx.heap.regexp_prototype_id() {
        return Err(regexp_ops::type_error(ctx.heap, "RegExp.prototype.compile called on incompatible receiver"));
    }
    let pattern = args.get(1).cloned().unwrap_or(Value::Undefined);
    let flags = args.get(2).cloned().unwrap_or(Value::Undefined);
    if regexp_ops::is_regexp_object(&pattern, ctx.heap) && !absent(args.get(2)) {
        return Err(regexp_ops::type_error(ctx.heap, "flags must be undefined when the pattern is a RegExp"));
    }
    if !is_object(&pattern) && !is_object(&flags) && !matches!(flags, Value::Symbol(_)) && !matches!(pattern, Value::Symbol(_)) {
        return regexp_ops::reinitialize(target, of_value(&pattern), of_value(&flags).to_string(), ctx.heap);
    }
    start(Resolving { original: pattern.clone(), args: vec![pattern, flags, this], without_new: false, compiling: true, stage: Stage::Matcher, pattern_is_regexp: false }, ctx)
}

fn start(machine: Resolving, ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let step = Box::new(machine).begin(ctx.heap);
    native_call::run(step, ctx.heap)
}

impl Resolving {
    fn begin(mut self: Box<Self>, heap: &mut Heap) -> NativeStep {
        if self.compiling || !is_object(&self.original) {
            self.pattern_is_regexp = regexp_ops::is_regexp_object(&self.original, heap);
            return self.resolve(heap);
        }
        self.read("Symbol.match", Stage::Matcher, heap)
    }

    fn read(mut self: Box<Self>, key: &str, stage: Stage, heap: &mut Heap) -> NativeStep {
        let target = self.original.clone();
        self.stage = stage;
        if let Some(getter) = native_call::getter_of(&target, key, heap) {
            return NativeStep::Repeat { callee: getter, this_arg: target, args: Vec::new(), then: self };
        }
        if let Some((callee, args)) = native_call::proxy_get(&target, key, heap) {
            return NativeStep::Repeat { callee, this_arg: Value::Undefined, args, then: self };
        }
        let value = crate::vm::props::resolve_get_prop(&target, key, None, heap);
        self.arrived(value, heap)
    }

    fn arrived(mut self: Box<Self>, value: Value, heap: &mut Heap) -> NativeStep {
        match self.stage {
            Stage::Matcher => {
                self.pattern_is_regexp = match value {
                    Value::Undefined => regexp_ops::is_regexp_object(&self.original, heap),
                    other => is_truthy(&other),
                };
                if self.without_new && self.pattern_is_regexp && absent(self.args.get(1)) {
                    return self.read("constructor", Stage::Constructor, heap);
                }
                self.resolve(heap)
            }
            Stage::Constructor => {
                if value == heap.intrinsic("RegExp") {
                    return NativeStep::Done(self.original.clone());
                }
                self.resolve(heap)
            }
            Stage::Source => {
                self.args[0] = value;
                if absent(self.args.get(1)) {
                    return self.read("flags", Stage::Flags, heap);
                }
                self.finish(heap)
            }
            Stage::Flags => {
                self.args[1] = value;
                self.finish(heap)
            }
        }
    }

    fn resolve(mut self: Box<Self>, heap: &mut Heap) -> NativeStep {
        if let Some((pattern, flags)) = regexp_ops::origin_of(&self.original, heap) {
            self.args[0] = Value::String(pattern);
            if absent(self.args.get(1)) {
                self.args[1] = Value::String(JsStr::from(flags));
            }
            return self.finish(heap);
        }
        if self.pattern_is_regexp {
            return self.read("source", Stage::Source, heap);
        }
        self.finish(heap)
    }

    fn finish(mut self: Box<Self>, heap: &mut Heap) -> NativeStep {
        self.args.truncate(if self.compiling { 3 } else { 2 });
        let method = Method::Stepping(if self.compiling { recompile } else { construct });
        let kinds: &'static [Arg] = if self.compiling { &[Arg::OptionalText, Arg::OptionalText, Arg::Object] } else { &[Arg::OptionalText, Arg::OptionalText] };
        string_args::begin(method, kinds, false, self.args, heap)
    }
}

impl Turns for Resolving {
    fn turn(self: Box<Self>, result: Value, heap: &mut Heap) -> NativeStep {
        self.arrived(result, heap)
    }

    fn held(&self, out: &mut Vec<Value>) -> bool {
        out.extend(self.args.iter().cloned());
        true
    }
}

fn text(value: &Value) -> JsStr {
    match value {
        Value::String(text) => text.clone(),
        _ => JsStr::default(),
    }
}

fn of_value(value: &Value) -> JsStr {
    match value {
        Value::Undefined => JsStr::default(),
        other => other.text(),
    }
}

fn settle(result: Result<Value, BuiltinError>, heap: &mut Heap) -> NativeStep {
    match result {
        Ok(value) => NativeStep::Done(value),
        Err(BuiltinError::Throw(thrown)) => NativeStep::Throw(thrown),
        Err(_) => NativeStep::Throw(error::type_error(&[Value::String(JsStr::from("unsupported call".to_string()))], heap)),
    }
}

fn construct(args: &[Value], heap: &mut Heap) -> NativeStep {
    settle(regexp_ops::construct_from(text(&args[0]), text(&args[1]).to_string(), heap), heap)
}

fn recompile(args: &[Value], heap: &mut Heap) -> NativeStep {
    let Value::Object(target) = args[2] else { return NativeStep::Done(Value::Undefined) };
    settle(regexp_ops::reinitialize(target, text(&args[0]), text(&args[1]).to_string(), heap), heap)
}
