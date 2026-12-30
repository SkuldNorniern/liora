//! The legacy static properties of `RegExp`: `$1` to `$9`, `input`, `lastMatch`, `lastParen`,
//! `leftContext`, `rightContext` and their short names. They show the last match of a `RegExp`
//! made by the constructor itself, and throw once a subclass instance has matched.
use super::{BuiltinContext, BuiltinError, error};
use crate::runtime::regex::Captures;
use crate::runtime::{Heap, JsStr, Value};

/// Ends the flags of a RegExp literal in the engine's own scripts, whose matches the legacy
/// properties do not show.
pub(crate) const INTERNAL_REGEXP_FLAG: char = '\u{FDD0}';

#[derive(Default)]
pub(crate) struct LegacyRegExp {
    pub(crate) internal: std::collections::HashSet<usize>,
    invalid: bool,
    input: JsStr,
    matched: Option<(JsStr, Captures)>,
}

impl LegacyRegExp {
    pub(crate) fn record(&mut self, text: &JsStr, captures: &Captures) {
        self.invalid = false;
        self.input = text.clone();
        self.matched = Some((text.clone(), captures.clone()));
    }

    pub(crate) fn invalidate(&mut self) {
        self.invalid = true;
    }
}

fn receiver(args: &[Value], heap: &mut Heap) -> Result<(), BuiltinError> {
    match (args.first(), heap.intrinsic("RegExp")) {
        (Some(Value::Object(this)), Value::Object(regexp)) if *this == regexp && !heap.realm.legacy_regexp.invalid => Ok(()),
        _ => Err(BuiltinError::Throw(error::type_error(&[Value::String(JsStr::from("RegExp legacy accessor receiver must be RegExp"))], heap))),
    }
}

fn span(heap: &Heap, pick: impl Fn(&JsStr, &Captures) -> JsStr) -> Value {
    Value::String(heap.realm.legacy_regexp.matched.as_ref().map_or_else(JsStr::default, |(text, captures)| pick(text, captures)))
}

fn paren(args: &[Value], ctx: &mut BuiltinContext, index: usize) -> Result<Value, BuiltinError> {
    receiver(args, ctx.heap)?;
    Ok(span(ctx.heap, |text, captures| captures.get(index).copied().flatten().map_or_else(JsStr::default, |(from, to)| text.slice_units(from, to))))
}

macro_rules! parens {
    ($($name:ident $index:literal),*) => {
        $(pub fn $name(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
            paren(args, ctx, $index)
        })*
    };
}

parens!(legacy_get_paren1 1, legacy_get_paren2 2, legacy_get_paren3 3, legacy_get_paren4 4, legacy_get_paren5 5, legacy_get_paren6 6, legacy_get_paren7 7, legacy_get_paren8 8, legacy_get_paren9 9);

pub fn legacy_get_input(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    receiver(args, ctx.heap)?;
    Ok(Value::String(ctx.heap.realm.legacy_regexp.input.clone()))
}

pub fn legacy_set_input(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    receiver(args, ctx.heap)?;
    ctx.heap.realm.legacy_regexp.input = args.get(1).unwrap_or(&Value::Undefined).text();
    Ok(Value::Undefined)
}

pub fn legacy_get_last_match(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    paren(args, ctx, 0)
}

pub fn legacy_get_last_paren(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    receiver(args, ctx.heap)?;
    Ok(span(ctx.heap, |text, captures| match captures.len() {
        0 | 1 => JsStr::default(),
        count => captures[count - 1].map_or_else(JsStr::default, |(from, to)| text.slice_units(from, to)),
    }))
}

pub fn legacy_get_left_context(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    receiver(args, ctx.heap)?;
    Ok(span(ctx.heap, |text, captures| captures[0].map_or_else(JsStr::default, |(from, _)| text.slice_units(0, from))))
}

pub fn legacy_get_right_context(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    receiver(args, ctx.heap)?;
    Ok(span(ctx.heap, |text, captures| captures[0].map_or_else(JsStr::default, |(_, to)| text.slice_units(to, text.units()))))
}

/// The RegExp `id` has matched: updates what the legacy properties show.
pub(crate) fn matched(id: usize, text: &JsStr, captures: &Captures, heap: &mut Heap) {
    if heap.realm.legacy_regexp.internal.contains(&id) {
        return;
    }
    if heap.get_proto(id) == heap.regexp_prototype_id() {
        heap.realm.legacy_regexp.record(text, captures);
    } else {
        heap.realm.legacy_regexp.invalidate();
    }
}
