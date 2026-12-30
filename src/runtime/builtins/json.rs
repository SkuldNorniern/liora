use crate::runtime::JsStr;
use crate::runtime::js_str::TextBuilder;
use std::rc::Rc;

use super::native_call::{self, NativeStep};
use super::{BuiltinContext, BuiltinError, error, is_callable_value};
use crate::runtime::{Heap, Value};

const RAW_KEY: &str = "__liora_raw_json";

fn syntax(message: &str, heap: &mut Heap) -> BuiltinError {
    BuiltinError::Throw(error::syntax_error(&[Value::String(JsStr::from(message.to_string()))], heap))
}

/// `JSON.rawJSON(text)`: a frozen object whose `rawJSON` is the text of one primitive.
pub fn raw_json(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let text = args.first().map_or_else(|| "undefined".into(), Value::text);
    let edge = |unit: Option<u16>| matches!(unit, Some(9 | 10 | 13 | 32));
    if text.units() == 0 || edge(text.unit_at(0)) || edge(text.unit_at(text.units() - 1)) {
        return Err(syntax("Invalid value for JSON.rawJSON", ctx.heap));
    }
    match crate::runtime::json_parse(&text, ctx.heap) {
        Ok(Value::Object(_) | Value::Array(_)) => return Err(syntax("JSON.rawJSON cannot hold an object or array", ctx.heap)),
        Ok(_) => {}
        Err(_) => return Err(syntax("Invalid value for JSON.rawJSON", ctx.heap)),
    }
    let id = ctx.heap.alloc_object();
    ctx.heap.set_prototype(id, None);
    ctx.heap.define_own_data(id, "rawJSON", Value::String(text), crate::runtime::heap::property_map::attr::ENUMERABLE);
    ctx.heap.define_own_data(id, RAW_KEY, Value::Bool(true), 0);
    ctx.heap.prevent_extensions(id);
    Ok(Value::Object(id))
}

/// For `realm/generic.js`: "number" or "string" for an object wrapping one, else "".
pub fn wrapper_kind(args: &[Value], heap: &mut Heap) -> Value {
    let kind = match args.first() {
        Some(Value::Object(id)) => match heap.wrapped_primitive(*id) {
            Some(Value::Number(_) | Value::Int(_)) => "number",
            Some(Value::String(_)) => "string",
            _ => "",
        },
        _ => "",
    };
    Value::String(JsStr::from(kind.to_string()))
}

pub fn is_raw_json(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    Ok(Value::Bool(matches!(args.first(), Some(Value::Object(id)) if ctx.heap.object_has_own_property(*id, RAW_KEY))))
}

pub fn parse(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    // The text is ToString(argument): JSON.parse(null) parses "null".
    let s = args.first().map_or_else(|| "undefined".into(), Value::text);
    let reviver = args.get(1).cloned().unwrap_or(Value::Undefined);
    if is_callable_value(&reviver, ctx.heap)
        && let Some(callee) = ctx.heap.generic_builtin("parseRevive")
    {
        let step = NativeStep::Call { callee, this_arg: Value::Undefined, args: vec![Value::String(s), reviver], then: Box::new(|revived, _| NativeStep::Done(revived)) };
        return native_call::run(step, ctx.heap);
    }
    match crate::runtime::json_parse(&s, ctx.heap) {
        Ok(v) => Ok(v),
        Err(e) => {
            let message = Value::String(JsStr::from(format!("{} in JSON at position {}", e.message, e.offset)));
            Err(BuiltinError::Throw(error::syntax_error(&[message], ctx.heap)))
        }
    }
}

fn holder_get(heap: &Heap, holder: &Value, key: &str) -> Value {
    match holder {
        Value::Object(id) => heap.get_prop(*id, key),
        Value::Array(id) => heap.get_array_prop(*id, key),
        _ => Value::Undefined,
    }
}

/// What `JSON.stringify` filters with: a replacer function, or a property
/// list from an array replacer.
struct Filter {
    replacer: Option<Value>,
    allow: Option<Vec<String>>,
    /// The indentation unit from the `space` argument; empty for compact text.
    gap: JsStr,
}

/// One item of the serialization walk. A `Prop` is a value waiting to be
/// serialized under `key` of `holder`; an `Obj` is a container whose children
/// are being serialized into `out`, in `keys` order.
enum Ser {
    Prop {
        holder: Value,
        key: String,
        value: Value,
        stage: u8,
    },
    Obj {
        source: Value,
        out: Value,
        keys: Vec<String>,
        next: usize,
    },
}

pub fn stringify(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let arg = args.first().cloned().unwrap_or(Value::Undefined);
    let replacer = args.get(1).cloned().unwrap_or(Value::Undefined);
    let space = args.get(2).cloned().unwrap_or(Value::Undefined);
    if needs_preparing(&replacer, &space, ctx.heap)
        && let Some(callee) = ctx.heap.generic_builtin("jsonPrepare")
    {
        let step = NativeStep::call_with(callee, Value::Undefined, vec![replacer.clone(), space], vec![arg, replacer], prepared);
        return native_call::run(step, ctx.heap);
    }
    let allow = match &replacer {
        Value::Array(id) => Some(property_list(ctx.heap, *id)),
        _ => None,
    };
    native_call::run(begin(arg, replacer, allow, &space, ctx.heap), ctx.heap)
}

/// Whether the replacer or the space needs script's own conversions: an array replacer with
/// objects in it, a proxy, or an object as the space.
fn needs_preparing(replacer: &Value, space: &Value, heap: &Heap) -> bool {
    let unusual = match replacer {
        Value::Array(id) => heap.array_elements(*id).is_none_or(|items| items.iter().any(|item| !matches!(item, Value::String(_) | Value::Int(_) | Value::Number(_)))),
        Value::Object(id) => heap.is_proxy_object(*id),
        _ => false,
    };
    unusual || matches!(space, Value::Object(_))
}

fn prepared(state: Vec<Value>, result: Value, heap: &mut Heap) -> NativeStep {
    let [arg, replacer] = <[Value; 2]>::try_from(state).unwrap_or([Value::Undefined, Value::Undefined]);
    let (list, space) = match &result {
        Value::Array(id) => (heap.get_array_prop(*id, "0"), heap.get_array_prop(*id, "1")),
        _ => (Value::Undefined, Value::Undefined),
    };
    let allow = match &list {
        Value::Array(id) => Some(heap.array_elements(*id).unwrap_or(&[]).iter().map(|name| name.text().carrier().into_owned()).collect()),
        _ => None,
    };
    begin(arg, replacer, allow, &space, heap)
}

fn begin(arg: Value, replacer: Value, allow: Option<Vec<String>>, space: &Value, heap: &mut Heap) -> NativeStep {
    let replacer = is_callable_value(&replacer, heap).then_some(replacer);
    let filter = Filter { replacer, allow, gap: gap_from_space(space, heap) };
    if filter.replacer.is_none()
        && filter.allow.is_none()
        && let Some(text) = crate::runtime::json::plain_json(&arg, heap)
    {
        return NativeStep::Done(Value::String(if filter.gap.is_empty() { text.into() } else { indent_json(&text, &filter.gap) }));
    }
    let root_id = heap.alloc_object();
    let root = Value::Object(root_id);
    heap.set_prop(root_id, "", arg.clone());
    let stack = vec![Ser::Prop { holder: root, key: String::new(), value: arg, stage: 0 }];
    ser_step(stack, Rc::new(filter), heap)
}

/// The indentation unit a `space` argument asks for: a number of spaces
/// (at most 10) or the first 10 characters of a string.
fn gap_from_space(space: &Value, heap: &Heap) -> JsStr {
    let space = match space {
        Value::Object(id) => heap.wrapped_primitive(*id).unwrap_or(Value::Undefined),
        other => other.clone(),
    };
    match space {
        Value::Int(n) if n >= 1 => JsStr::from(" ".repeat(n.min(10) as usize)),
        Value::Number(n) if n >= 1.0 => JsStr::from(" ".repeat(n.min(10.0) as usize)),
        Value::String(s) => s.slice_units(0, 10),
        _ => JsStr::default(),
    }
}

/// Re-lays compact JSON text with one member or element per line, each
/// indented by `gap` per level. Only structural characters outside strings
/// are rewritten.
fn indent_json(compact: &str, gap: &JsStr) -> JsStr {
    let chars: Vec<char> = compact.chars().collect();
    let mut out = TextBuilder::default();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let newline = |out: &mut TextBuilder, depth: usize| {
        out.push('\n'.encode_utf8(&mut [0; 4]));
        for _ in 0..depth {
            out.push_js(gap);
        }
    };
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if in_string {
            out.push(c.encode_utf8(&mut [0; 4]));
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        match c {
            '"' => {
                in_string = true;
                out.push(c.encode_utf8(&mut [0; 4]));
            }
            '{' | '[' => {
                let close = if c == '{' { '}' } else { ']' };
                out.push(c.encode_utf8(&mut [0; 4]));
                if chars.get(i + 1) == Some(&close) {
                    out.push(close.encode_utf8(&mut [0; 4]));
                    i += 2;
                    continue;
                }
                depth += 1;
                newline(&mut out, depth);
            }
            '}' | ']' => {
                depth = depth.saturating_sub(1);
                newline(&mut out, depth);
                out.push(c.encode_utf8(&mut [0; 4]));
            }
            ',' => {
                out.push(','.encode_utf8(&mut [0; 4]));
                newline(&mut out, depth);
            }
            ':' => out.push(": "),
            _ => out.push(c.encode_utf8(&mut [0; 4])),
        }
        i += 1;
    }
    out.finish_js()
}

/// The names an array replacer lists: strings and numbers, each once.
fn property_list(heap: &Heap, array_id: usize) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for value in heap.array_elements(array_id).unwrap_or(&[]) {
        let name = match value {
            Value::String(s) => s.carrier().into_owned(),
            Value::Int(n) => n.to_string().into(),
            Value::Number(n) => crate::runtime::value::number_to_js_string(*n),
            _ => continue,
        };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

struct Serializing {
    stack: Vec<Ser>,
    filter: Rc<Filter>,
    resume: Resume,
}

enum Resume {
    Value,
    Member(Value, String),
    ToJson,
}

impl super::native_call::Turns for Serializing {
    fn turn(self: Box<Self>, result: Value, heap: &mut Heap) -> NativeStep {
        let Serializing { mut stack, filter, resume } = *self;
        match resume {
            Resume::Member(holder, key) => stack.push(Ser::Prop { holder, key, value: result, stage: 0 }),
            Resume::Value => {
                if let Some(Ser::Prop { value, .. }) = stack.last_mut() {
                    *value = result;
                }
            }
            Resume::ToJson => {
                if is_callable_value(&result, heap)
                    && let Some(Ser::Prop { key, value, .. }) = stack.last()
                {
                    let this_arg = value.clone();
                    let args = vec![Value::String(JsStr::from_carrier(key))];
                    return NativeStep::Repeat { callee: result, this_arg, args, then: Box::new(Serializing { stack, filter, resume: Resume::Value }) };
                }
            }
        }
        ser_step(stack, filter, heap)
    }

    fn held(&self, out: &mut Vec<Value>) -> bool {
        for item in &self.stack {
            match item {
                Ser::Prop { holder, value, .. } => out.extend([holder.clone(), value.clone()]),
                Ser::Obj { source, out: target, .. } => out.extend([source.clone(), target.clone()]),
            }
        }
        out.extend(self.filter.replacer.iter().cloned());
        if let Resume::Member(holder, _) = &self.resume {
            out.push(holder.clone());
        }
        true
    }
}

/// Runs the serialization until the replacer or `toJSON` must be called, then
/// parks the rest of the walk in the continuation.
fn ser_step(mut stack: Vec<Ser>, filter: Rc<Filter>, heap: &mut Heap) -> NativeStep {
    loop {
        let Some(top) = stack.last_mut() else {
            return NativeStep::Done(Value::Undefined);
        };
        match top {
            Ser::Prop {
                holder,
                key,
                value,
                stage,
            } => match *stage {
                0 => {
                    *stage = 1;
                    if super::generic::is_proxy(value, heap)
                        && !is_callable_value(value, heap)
                        && let Some(callee) = heap.generic_builtin("jsonCopy")
                    {
                        let this_arg = value.clone();
                        let args = vec![Value::String(JsStr::from_carrier(&key))];
                        return NativeStep::Repeat {
                            callee,
                            this_arg,
                            args,
                            then: Box::new(Serializing { stack, filter, resume: Resume::Value }),
                        };
                    }
                    if let Some(getter) = to_json_getter(heap, value) {
                        let this_arg = value.clone();
                        return NativeStep::Repeat { callee: getter, this_arg, args: Vec::new(), then: Box::new(Serializing { stack, filter, resume: Resume::ToJson }) };
                    }
                    let to_json = to_json_method(heap, value);
                    if is_callable_value(&to_json, heap) {
                        let this_arg = value.clone();
                        let args = vec![Value::String(JsStr::from_carrier(&key))];
                        return NativeStep::Repeat {
                            callee: to_json,
                            this_arg,
                            args,
                            then: Box::new(Serializing { stack, filter, resume: Resume::Value }),
                        };
                    }
                }
                1 => {
                    *stage = 2;
                    if let Some(replacer) = filter.replacer.clone() {
                        let this_arg = holder.clone();
                        let args = vec![Value::String(JsStr::from_carrier(&key)), value.clone()];
                        return NativeStep::Repeat {
                            callee: replacer,
                            this_arg,
                            args,
                            then: Box::new(Serializing { stack, filter, resume: Resume::Value }),
                        };
                    }
                }
                _ => {
                    let value = value.clone();
                    if let Value::Object(id) = &value
                        && let Some(primitive) = heap.wrapped_primitive(*id)
                        && matches!(primitive, Value::Number(_) | Value::Int(_) | Value::String(_))
                    {
                        let hint = if matches!(primitive, Value::String(_)) { native_call::Hint::String } else { native_call::Hint::Number };
                        return native_call::to_primitive_then(value, hint, heap, Box::new(Serializing { stack, filter, resume: Resume::Value }));
                    }
                    stack.pop();
                    match normalize(heap, value, &stack, &filter) {
                        Norm::Container(frame) => stack.push(frame),
                        Norm::Circular => {
                            return NativeStep::Throw(error::type_error(
                                &[Value::String(
                                    JsStr::from("Converting circular structure to JSON".to_string(),
                                ))],
                                heap,
                            ));
                        }
                        Norm::Unserializable => {
                            return NativeStep::Throw(error::type_error(&[Value::String(JsStr::from("Do not know how to serialize a BigInt".to_string()))], heap));
                        }
                        Norm::Done(result) => {
                            if let Some(root) = complete(&mut stack, result, heap) {
                                return finish(root, heap, &filter.gap);
                            }
                        }
                    }
                }
            },
            Ser::Obj {
                source,
                keys,
                next,
                out,
            } => {
                if *next < keys.len() {
                    let key = keys[*next].clone();
                    // An accessor member is read by calling its getter; the
                    // serializer resumes with the value it returns.
                    let getter = match source {
                        Value::Object(id) => heap.accessor_getter(*id, &key),
                        _ => heap.array_index_accessor(source, &key).map(|(getter, _)| getter),
                    };
                    if let Some(getter) = getter.filter(|g| !matches!(g, Value::Undefined)) {
                        let holder = source.clone();
                        let resume_key = key.clone();
                        let this_arg = source.clone();
                        return NativeStep::Repeat {
                            callee: getter,
                            this_arg,
                            args: Vec::new(),
                            then: Box::new(Serializing { stack, filter, resume: Resume::Member(holder, resume_key) }),
                        };
                    }
                    let child = holder_get(heap, source, &key);
                    let holder = source.clone();
                    stack.push(Ser::Prop {
                        holder,
                        key,
                        value: child,
                        stage: 0,
                    });
                } else {
                    let out = out.clone();
                    stack.pop();
                    if let Some(root) = complete(&mut stack, Some(out), heap) {
                        return finish(root, heap, &filter.gap);
                    }
                }
            }
        }
    }
}

/// Hands a finished value to the container below it. With no container left
/// the root finished, and its value is returned.
fn complete(stack: &mut [Ser], result: Option<Value>, heap: &mut Heap) -> Option<Option<Value>> {
    let Some(Ser::Obj { out, keys, next, .. }) = stack.last_mut() else {
        return Some(result);
    };
    let key = keys[*next].clone();
    *next += 1;
    match out {
        Value::Array(id) => heap.array_push(*id, result.unwrap_or(Value::Null)),
        Value::Object(id) => {
            if let Some(value) = result {
                heap.set_prop(*id, &key, value);
            }
        }
        _ => {}
    }
    None
}

/// The text of the finished root, or undefined when it serializes to nothing.
fn finish(root: Option<Value>, heap: &mut Heap, gap: &JsStr) -> NativeStep {
    let text = match root {
        Some(value) => match crate::runtime::json_stringify(&value, heap) {
            Ok(Some(s)) => Value::String(if gap.is_empty() { s.into() } else { indent_json(&s, gap) }),
            _ => Value::Undefined,
        },
        None => Value::Undefined,
    };
    NativeStep::Done(text)
}

/// What a value serializes as, once `toJSON` and the replacer ran.
enum Norm {
    /// Its JSON value, or nothing (undefined) when it is skipped.
    Done(Option<Value>),
    /// A container to fill in, its children still to serialize.
    Container(Ser),
    /// A container already being serialized: a cycle.
    Circular,
    /// A BigInt.
    Unserializable,
}

/// How deep values may nest before the walk counts as a cycle.
const MAX_DEPTH: usize = crate::runtime::js_str::DEEPEST;

fn normalize(heap: &mut Heap, value: Value, stack: &[Ser], filter: &Filter) -> Norm {
    let value = match &value {
        Value::Object(id) if heap.object_has_own_property(*id, RAW_KEY) => return Norm::Done(Some(value)),
        Value::Object(id) => heap.wrapped_primitive(*id).filter(|inner| !matches!(inner, Value::Symbol(_))).unwrap_or(value),
        // Entries and dates are not properties: only what a script set on the value itself counts.
        Value::Map(_) | Value::Set(_) | Value::Date(_) | Value::Promise(_) | Value::Generator(_) => {
            Value::Object(heap.exotic_object(&value).unwrap_or_else(|| heap.alloc_object()))
        }
        _ => value,
    };
    if matches!(value, Value::BigInt(_)) {
        return Norm::Unserializable;
    }
    if matches!(value, Value::Undefined | Value::Symbol(_)) || is_callable_value(&value, heap) {
        return Norm::Done(None);
    }
    let (source_id, is_array) = match &value {
        Value::Object(id) => (*id, false),
        Value::Array(id) => (*id, true),
        _ => return Norm::Done(Some(value)),
    };
    let cyclic = stack.iter().any(|frame| match (frame, &value) {
        (Ser::Obj { source: Value::Object(a), .. }, Value::Object(b)) => a == b,
        (Ser::Obj { source: Value::Array(a), .. }, Value::Array(b)) => a == b,
        _ => false,
    });
    // A proxy that contains itself shows up as ever new copies.
    if cyclic || stack.len() > MAX_DEPTH {
        return Norm::Circular;
    }
    let (out, keys) = if is_array {
        let len = heap.array_len(source_id);
        (Value::Array(heap.alloc_array()), (0..len).map(|i| i.to_string()).collect())
    } else {
        let keys = match &filter.allow {
            Some(list) => list.clone(),
            None => super::object::visible_object_keys(heap, source_id),
        };
        (Value::Object(heap.alloc_object()), keys)
    };
    Norm::Container(Ser::Obj {
        source: value,
        out,
        keys,
        next: 0,
    })
}

/// The getter of an accessor `toJSON` a value inherits.
fn to_json_getter(heap: &Heap, value: &Value) -> Option<Value> {
    let start = match value {
        Value::Object(id) => *id,
        Value::BigInt(_) | Value::Array(_) => match heap.intrinsic(if matches!(value, Value::BigInt(_)) { "BigInt" } else { "Array" }) {
            Value::Object(ctor) => heap.get_prop(ctor, "prototype").as_object_id()?,
            _ => return None,
        },
        _ => return None,
    };
    heap.accessor_getter(start, "toJSON").filter(|getter| !matches!(getter, Value::Undefined))
}

/// The `toJSON` method a value inherits, if it has one.
fn to_json_method(heap: &Heap, value: &Value) -> Value {
    match value {
        Value::Object(id) => heap.get_prop(*id, "toJSON"),
        Value::Date(_) => match heap.intrinsic("Date") {
            Value::Object(ctor) => match heap.get_prop(ctor, "prototype") {
                Value::Object(proto) => heap.get_prop(proto, "toJSON"),
                _ => Value::Undefined,
            },
            _ => Value::Undefined,
        },
        Value::Map(_) | Value::Set(_) | Value::Promise(_) | Value::Generator(_) | Value::Array(_) | Value::BigInt(_) => {
            crate::vm::props::resolve_get_prop(value, "toJSON", None, heap)
        }
        _ => Value::Undefined,
    }
}

#[cfg(test)]
mod tests {
    use crate::driver::Driver;

    #[test]
    fn json_stringify_writes_maps_and_sets_as_objects() {
        let source = r#"
class Tagged extends Map { toJSON() { return [...this.keys()]; } }
function main() {
  var named = new Map([[1, 2]]); named.name = 'n';
  var got = JSON.stringify([new Map([[1, 2]]), new Set([1]), named, new Tagged([['k', 1]]), new Date(0), Promise.resolve(1),
    Object.defineProperty({ a: 1 }, 'hidden', { value: 2 })]);
  var want = '[{},{},{"name":"n"},["k"],"1970-01-01T00:00:00.000Z",{},{"a":1}]';
  if (got !== want) throw new Error(got);
  return JSON.stringify(new Map()) === '{}' ? 1 : 0;
}"#;
        assert_eq!(Driver::run(source).map_err(|error| error.to_string()), Ok(1));
    }

    #[test]
    fn json_stringify_reads_array_getters_once() {
        let source = r#"
function main() {
  var count = 0;
  var list = Object.defineProperty([], '0', { get() { count++; return list; }, enumerable: true });
  try { JSON.stringify(list); } catch (e) { if (!(e instanceof TypeError)) throw e; }
  var nested = Object.defineProperty([], '1', { get() { count++; return 7; }, enumerable: true });
  return count === 1 && JSON.stringify({ key: nested }) === '{"key":[null,7]}' && count === 2 ? 1 : 0;
}"#;
        assert_eq!(Driver::run(source).map_err(|error| error.to_string()), Ok(1));
    }

    #[test]
    fn json_stringify_calls_to_json_getters() {
        let source = r#"
function main() {
  var holder = Object.defineProperty({}, 'toJSON', { get() { return () => 5; } });
  Object.defineProperty(BigInt.prototype, 'toJSON', { get() { 'use strict'; return () => typeof this; } });
  return JSON.stringify({ a: holder, b: 1n }) === '{"a":5,"b":"bigint"}' ? 1 : 0;
}"#;
        assert_eq!(Driver::run(source).map_err(|error| error.to_string()), Ok(1));
    }

    #[test]
    fn json_parse_reviver_walks_bottom_up() {
        let r = Driver::run(
            "function main() {
  var s = 0;
  var r = JSON.parse('{\"a\":{\"$date\":5}}', function(k, v) { return v && typeof v === 'object' && '$date' in v ? 'REV' : v; });
  if (r.a === 'REV') s += 1;
  var d = JSON.parse('{\"x\":1,\"y\":2}', function(k, v) { return k === 'x' ? undefined : v; });
  if (!('x' in d) && d.y === 2) s += 2;
  var h = JSON.parse('{\"a\":1}', function(k, v) { return k === 'a' ? this.a + 10 : v; });
  if (h.a === 11) s += 4;
  var arr = JSON.parse('[1,2,3]', function(k, v) { return typeof v === 'number' ? v * 2 : v; });
  if (arr.join(',') === '2,4,6') s += 8;
  var order = [];
  JSON.parse('{\"a\":[1,{\"b\":2}]}', function(k, v) { order.push(k); return v; });
  if (order.join('|') === '0|b|1|a|') s += 16;
  return s;
}",
        );
        assert_eq!(r.ok(), Some(31));
    }

    #[test]
    fn json_stringify_space_indents_members_and_elements() {
        let source = concat!(
            "function main() {\n",
            "  var a = JSON.stringify({a: [1, {}]}, null, 2) === '{\\n  \"a\": [\\n    1,\\n    {}\\n  ]\\n}' ? 1 : 0;\n",
            "  var b = JSON.stringify([1], null, '--') === '[\\n--1\\n]' ? 2 : 0;\n",
            "  var c = JSON.stringify({x: 1}, null, 20) === '{\\n          \"x\": 1\\n}' ? 4 : 0;\n",
            "  var d = JSON.stringify({x: 1}, null, 0) === '{\"x\":1}' ? 8 : 0;\n",
            "  return a + b + c + d;\n",
            "}"
        );
        assert_eq!(Driver::run(source).ok(), Some(15));
    }

    #[test]
    fn json_stringify_replacer_shapes_the_output() {
        let r = Driver::run(
            "function main() {
  var s = 0;
  if (JSON.stringify({a: 1}, function(k, v) { return k === '' ? {x: 1} : v; }) === '{\"x\":1}') s += 1;
  if (JSON.stringify({a: 1, b: 2, c: 3}, ['c', 'a']) === '{\"c\":3,\"a\":1}') s += 2;
  var t = { toJSON: function(k) { return 'J' + k; } };
  if (JSON.stringify({p: t}, function(k, v) { return v === 'Jp' ? 'R' : v; }) === '{\"p\":\"R\"}') s += 4;
  var holder = null;
  JSON.stringify({q: 1}, function(k, v) { if (k === 'q') holder = this; return v; });
  if (holder && holder.q === 1) s += 8;
  if (JSON.stringify([1, 2], function(k, v) { return k === '0' ? undefined : v; }) === '[null,2]') s += 16;
  if (JSON.stringify({a: 1, b: 2}, function(k, v) { return k === 'a' ? undefined : v; }) === '{\"b\":2}') s += 32;
  if (JSON.stringify(new Date(0)) === '\"1970-01-01T00:00:00.000Z\"') s += 64;
  return s;
}",
        );
        assert_eq!(r.ok(), Some(127));
    }

    #[test]
    fn json_raw_text_is_written_as_given_and_revivers_see_sources() {
        let source = r#"
function main() {
  var raw = JSON.rawJSON('12345678901234567890');
  var text = JSON.stringify({ n: raw, a: [raw] });
  if (text !== '{"n":12345678901234567890,"a":[12345678901234567890]}') throw new Error(text);
  if (!JSON.isRawJSON(raw) || JSON.isRawJSON({ rawJSON: '1' }) || !Object.isFrozen(raw)) throw new Error('slots');
  var seen = [];
  JSON.parse('{"a":1.0,"b":[true,"x"]}', function (k, v, context) { seen.push(k + ':' + context.source); return v; });
  if (seen.join('|') !== 'a:1.0|0:true|1:"x"|b:undefined|:undefined') throw new Error(seen.join('|'));
  try { JSON.rawJSON('{}'); } catch (e) { return e instanceof SyntaxError ? 1 : 0; }
  return 0;
}"#;
        assert_eq!(Driver::run(source).map_err(|error| error.to_string()), Ok(1));
    }
}
