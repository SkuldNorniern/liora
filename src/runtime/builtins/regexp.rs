use crate::runtime::JsStr;
use crate::runtime::js_str::TextBuilder;
use crate::runtime::builtins::regexp_ops;
use crate::runtime::{Heap, Value};

use super::{BuiltinContext, BuiltinError, error};

const LEGACY_PAREN_1_KEY: &str = "__legacy_regexp_paren1";
const LEGACY_PAREN_2_KEY: &str = "__legacy_regexp_paren2";
const LEGACY_PAREN_3_KEY: &str = "__legacy_regexp_paren3";
const LEGACY_PAREN_4_KEY: &str = "__legacy_regexp_paren4";
const LEGACY_PAREN_5_KEY: &str = "__legacy_regexp_paren5";
const LEGACY_PAREN_6_KEY: &str = "__legacy_regexp_paren6";
const LEGACY_PAREN_7_KEY: &str = "__legacy_regexp_paren7";
const LEGACY_PAREN_8_KEY: &str = "__legacy_regexp_paren8";
const LEGACY_PAREN_9_KEY: &str = "__legacy_regexp_paren9";
const LEGACY_INPUT_KEY: &str = "__legacy_regexp_input";
const LEGACY_LAST_MATCH_KEY: &str = "__legacy_regexp_last_match";
const LEGACY_LAST_PAREN_KEY: &str = "__legacy_regexp_last_paren";
const LEGACY_LEFT_CONTEXT_KEY: &str = "__legacy_regexp_left_context";
const LEGACY_RIGHT_CONTEXT_KEY: &str = "__legacy_regexp_right_context";


pub fn create(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    super::regexp_create::create(args, ctx)
}

/// `new RegExp(...)`: always a new object, even for a RegExp argument.
pub fn construct(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    ctx.heap.constructing_builtin = true;
    super::regexp_create::create(args, ctx)
}

fn regexp_constructor_id(heap: &Heap) -> Option<usize> {
    match heap.intrinsic("RegExp") {
        Value::Object(id) => Some(id),
        _ => None,
    }
}

fn ensure_legacy_receiver(receiver: &Value, heap: &mut Heap) -> Result<usize, BuiltinError> {
    let expected_id = regexp_constructor_id(heap);
    match (receiver, expected_id) {
        (Value::Object(receiver_id), Some(regexp_id)) if *receiver_id == regexp_id => Ok(regexp_id),
        _ => Err(BuiltinError::Throw(error::type_error(
            &[Value::String(
                JsStr::from("RegExp legacy accessor receiver must be RegExp".to_string(),
            ))],
            heap,
        ))),
    }
}

fn legacy_get_slot(args: &[Value], slot_key: &str, heap: &mut Heap) -> Result<Value, BuiltinError> {
    let receiver = args.first().cloned().unwrap_or(Value::Undefined);
    let regexp_id = ensure_legacy_receiver(&receiver, heap)?;
    Ok(heap.get_prop(regexp_id, slot_key))
}

fn legacy_set_slot(args: &[Value], slot_key: &str, heap: &mut Heap) -> Result<Value, BuiltinError> {
    let receiver = args.first().cloned().unwrap_or(Value::Undefined);
    let regexp_id = ensure_legacy_receiver(&receiver, heap)?;
    let new_value = args.get(1).cloned().unwrap_or(Value::Undefined);
    heap.set_prop(regexp_id, slot_key, Value::String(JsStr::from(new_value.to_string())));
    Ok(Value::Undefined)
}

/// The receiver of a RegExp accessor: a RegExp instance, or RegExp.prototype
/// itself, which has no pattern. Anything else is a TypeError.
enum AccessorReceiver {
    Instance(usize),
    Prototype,
}

fn accessor_receiver(args: &[Value], name: &str, heap: &mut Heap) -> Result<AccessorReceiver, BuiltinError> {
    if let Some(Value::Object(id)) = args.first() {
        if heap.object_has_own_property(*id, "__regexp_pattern") {
            return Ok(AccessorReceiver::Instance(*id));
        }
        if heap.regexp_prototype_id() == Some(*id) {
            return Ok(AccessorReceiver::Prototype);
        }
    }
    Err(BuiltinError::Throw(error::type_error(
        &[Value::String(JsStr::from(format!("RegExp.prototype.{name} getter called on a non-RegExp receiver")))],
        heap,
    )))
}

/// `RegExp.prototype.<flag>`: whether the instance has the flag; undefined on
/// the prototype itself.
fn flag_accessor(args: &[Value], heap: &mut Heap, letter: char, name: &str) -> Result<Value, BuiltinError> {
    match accessor_receiver(args, name, heap)? {
        AccessorReceiver::Instance(id) => {
            let stored = regexp_ops::stored_flags(id, heap);
            Ok(Value::Bool(stored.contains(letter)))
        }
        AccessorReceiver::Prototype => Ok(Value::Undefined),
    }
}

pub fn get_global(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    flag_accessor(args, ctx.heap, 'g', "global")
}

pub fn get_ignore_case(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    flag_accessor(args, ctx.heap, 'i', "ignoreCase")
}

pub fn get_multiline(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    flag_accessor(args, ctx.heap, 'm', "multiline")
}

pub fn get_dot_all(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    flag_accessor(args, ctx.heap, 's', "dotAll")
}

pub fn get_unicode(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    flag_accessor(args, ctx.heap, 'u', "unicode")
}

pub fn get_unicode_sets(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    flag_accessor(args, ctx.heap, 'v', "unicodeSets")
}

pub fn get_sticky(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    flag_accessor(args, ctx.heap, 'y', "sticky")
}

pub fn get_has_indices(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    flag_accessor(args, ctx.heap, 'd', "hasIndices")
}

pub fn get_source(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    match accessor_receiver(args, "source", ctx.heap)? {
        AccessorReceiver::Instance(id) => {
            let pattern = regexp_ops::stored_pattern(id, ctx.heap);
            Ok(Value::String(regexp_ops::source_of_pattern(&pattern)))
        }
        AccessorReceiver::Prototype => Ok(Value::String(JsStr::from("(?:)".to_string()))),
    }
}

pub fn get_flags(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    match accessor_receiver(args, "flags", ctx.heap)? {
        AccessorReceiver::Instance(id) => {
            let stored = regexp_ops::stored_flags(id, ctx.heap);
            Ok(Value::String(JsStr::from(regexp_ops::canonical_flags(&stored))))
        }
        AccessorReceiver::Prototype => Ok(Value::String(JsStr::from(String::new()))),
    }
}

pub fn legacy_get_paren1(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    legacy_get_slot(args, LEGACY_PAREN_1_KEY, ctx.heap)
}

pub fn legacy_get_paren2(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    legacy_get_slot(args, LEGACY_PAREN_2_KEY, ctx.heap)
}

pub fn legacy_get_paren3(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    legacy_get_slot(args, LEGACY_PAREN_3_KEY, ctx.heap)
}

pub fn legacy_get_paren4(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    legacy_get_slot(args, LEGACY_PAREN_4_KEY, ctx.heap)
}

pub fn legacy_get_paren5(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    legacy_get_slot(args, LEGACY_PAREN_5_KEY, ctx.heap)
}

pub fn legacy_get_paren6(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    legacy_get_slot(args, LEGACY_PAREN_6_KEY, ctx.heap)
}

pub fn legacy_get_paren7(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    legacy_get_slot(args, LEGACY_PAREN_7_KEY, ctx.heap)
}

pub fn legacy_get_paren8(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    legacy_get_slot(args, LEGACY_PAREN_8_KEY, ctx.heap)
}

pub fn legacy_get_paren9(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    legacy_get_slot(args, LEGACY_PAREN_9_KEY, ctx.heap)
}

pub fn legacy_get_input(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    legacy_get_slot(args, LEGACY_INPUT_KEY, ctx.heap)
}

pub fn legacy_set_input(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    legacy_set_slot(args, LEGACY_INPUT_KEY, ctx.heap)
}

pub fn legacy_get_last_match(
    args: &[Value],
    ctx: &mut BuiltinContext,
) -> Result<Value, BuiltinError> {
    legacy_get_slot(args, LEGACY_LAST_MATCH_KEY, ctx.heap)
}

pub fn legacy_get_last_paren(
    args: &[Value],
    ctx: &mut BuiltinContext,
) -> Result<Value, BuiltinError> {
    legacy_get_slot(args, LEGACY_LAST_PAREN_KEY, ctx.heap)
}

pub fn legacy_get_left_context(
    args: &[Value],
    ctx: &mut BuiltinContext,
) -> Result<Value, BuiltinError> {
    legacy_get_slot(args, LEGACY_LEFT_CONTEXT_KEY, ctx.heap)
}

pub fn legacy_get_right_context(
    args: &[Value],
    ctx: &mut BuiltinContext,
) -> Result<Value, BuiltinError> {
    legacy_get_slot(args, LEGACY_RIGHT_CONTEXT_KEY, ctx.heap)
}

pub fn compile(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    super::regexp_create::compile(args, ctx)
}

pub fn symbol_match(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    regexp_ops::string_match(args.get(1).unwrap_or(&Value::Undefined), args.first(), ctx.heap)
}

pub fn symbol_match_all(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    regexp_ops::string_match_all(args.get(1).unwrap_or(&Value::Undefined), args.first(), ctx.heap)
}

pub fn symbol_search(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    regexp_ops::string_search(args.get(1).unwrap_or(&Value::Undefined), args.first(), ctx.heap)
}

pub fn symbol_replace(args: &[Value], heap: &mut Heap) -> super::native_call::NativeStep {
    regexp_ops::replace_step(args.get(1).unwrap_or(&Value::Undefined), args.first().unwrap_or(&Value::Undefined), args.get(2).unwrap_or(&Value::Undefined), false, heap)
}

pub fn symbol_split(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    regexp_ops::string_split(args.get(1).unwrap_or(&Value::Undefined), args.first().unwrap_or(&Value::Undefined), args.get(2), ctx.heap)
}

/// `RegExp.escape(string)`: the text as a pattern that matches exactly it.
pub fn escape(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let Some(Value::String(text)) = args.first() else {
        return Err(BuiltinError::Throw(error::type_error(&[Value::String(JsStr::from("RegExp.escape requires a string".to_string()))], ctx.heap)));
    };
    let mut out = TextBuilder::default();
    for (index, point) in text.to_code_points().into_iter().enumerate() {
        let c = char::from_u32(point);
        let escaped = |out: &mut TextBuilder, point: u32| out.push(&if point <= 0xFF { format!("\\x{point:02x}") } else { format!("\\u{point:04x}") });
        match c {
            None => escaped(&mut out, point),
            Some('0'..='9' | 'a'..='z' | 'A'..='Z') if index == 0 => escaped(&mut out, point),
            Some(c @ ('^' | '$' | '\\' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '/')) => {
                out.push("\\");
                out.push(c.encode_utf8(&mut [0; 4]));
            }
            Some('\t') => out.push("\\t"),
            Some('\n') => out.push("\\n"),
            Some('\u{b}') => out.push("\\v"),
            Some('\u{c}') => out.push("\\f"),
            Some('\r') => out.push("\\r"),
            Some(',' | '-' | '=' | '<' | '>' | '#' | '&' | '!' | '%' | ':' | ';' | '@' | '~' | '\'' | '`' | '"') => escaped(&mut out, point),
            Some(c) if crate::runtime::regex::is_space(c) => escaped(&mut out, point),
            Some(c) => out.push(c.encode_utf8(&mut [0; 4])),
        }
    }
    Ok(Value::String(out.finish_js()))
}
