//! Everything that runs a regular expression: `RegExp` construction,
//! `exec`/`test`, and the `String` methods `match`, `matchAll`, `search`,
//! `replace`, `replaceAll` and `split`. Positions are character indices.
//! Function replacers are called through [`native_call`](super::native_call).
use super::iterator::{IteratorKind, Walk, Yields};
use crate::runtime::js_str::{JsStr, TextBuilder};

use std::rc::Rc;

use super::native_call;
use super::regex_engine::{self, Captures, Regex};
use super::{BuiltinContext, BuiltinError, error, is_callable_value, to_number};
use crate::runtime::{Heap, Value};

fn syntax_error(heap: &mut Heap, message: String) -> BuiltinError {
    BuiltinError::Throw(error::syntax_error(&[Value::String(JsStr::from(message))], heap))
}

fn type_error(heap: &mut Heap, message: &str) -> BuiltinError {
    BuiltinError::Throw(error::type_error(&[Value::String(JsStr::from(message.to_string()))], heap))
}

fn text_of(value: &Value) -> String {
    match value {
        Value::String(text) => text.to_string().into(),
        other => other.to_string(),
    }
}

thread_local! {
    /// The last text matched and its characters: a tokenizer runs `exec` on one text over
    /// and over, and splitting it each time makes that quadratic.
    static LAST_TEXT: std::cell::RefCell<Option<(JsStr, Rc<Vec<char>>)>> = const { std::cell::RefCell::new(None) };
}

/// The text a value converts to, with its characters.
fn characters_of(value: &Value) -> (JsStr, Rc<Vec<char>>) {
    let text = match value {
        Value::String(text) => text.clone(),
        other => JsStr::from(other.to_string()),
    };
    if text.as_str().len() < 32 {
        let characters = Rc::new(text.as_str().chars().collect());
        return (text, characters);
    }
    LAST_TEXT.with(|cell| {
        let mut last = cell.borrow_mut();
        if let Some((known, characters)) = last.as_ref()
            && JsStr::ptr_eq(known, &text)
        {
            return (text, characters.clone());
        }
        let characters: Rc<Vec<char>> = Rc::new(text.as_str().chars().collect());
        *last = Some((text.clone(), characters.clone()));
        (text, characters)
    })
}

/// The UTF-16 index of the character index `index` of `text`, which `input` spells.
fn to_units(input: &JsStr, text: &[char], index: usize) -> usize {
    if input.units() == text.len() {
        return index;
    }
    index + text[..index.min(text.len())].iter().filter(|c| **c as u32 > 0xFFFF).count()
}

/// The character index that holds UTF-16 index `units` of `text`. An index inside a pair is the
/// pair, or with `forward` the character after it.
fn from_units(input: &JsStr, text: &[char], units: usize, forward: bool) -> usize {
    if input.units() == text.len() {
        return units;
    }
    let mut at = 0;
    for (index, c) in text.iter().enumerate() {
        let width = c.len_utf16();
        if at + width > units {
            return if forward && at < units { index + 1 } else { index };
        }
        at += width;
    }
    text.len() + (units - at)
}

fn index_value(index: usize) -> Value {
    i32::try_from(index).map(Value::Int).unwrap_or(Value::Number(index as f64))
}

/// The pattern and flags of a RegExp object, when `value` is one.
fn source_of(value: &Value, heap: &Heap) -> Option<(usize, String, String)> {
    let Value::Object(id) = value else { return None };
    if !heap.object_has_own_property(*id, "__regexp_pattern") {
        return None;
    }
    match (heap.get_prop(*id, "__regexp_pattern"), heap.get_prop(*id, "__regexp_flags")) {
        (Value::String(pattern), Value::String(flags)) => Some((*id, pattern.into(), flags.into())),
        (Value::String(pattern), _) => Some((*id, pattern.into(), String::new())),
        _ => None,
    }
}

fn compiled(pattern: &str, flags: &str, heap: &mut Heap) -> Result<Rc<Regex>, BuiltinError> {
    regex_engine::compile(pattern, flags).map_err(|message| syntax_error(heap, message))
}

/// `source` as a literal would spell it: unescaped `/` outside classes and
/// line terminators escaped.
fn escape_source(pattern: &str) -> String {
    if pattern.is_empty() {
        return "(?:)".to_string();
    }
    let mut out = String::with_capacity(pattern.len());
    let (mut escaped, mut in_class) = (false, false);
    for c in pattern.chars() {
        match c {
            '/' if !escaped && !in_class => out.push_str("\\/"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            _ => out.push(c),
        }
        if !escaped {
            match c {
                '[' => in_class = true,
                ']' => in_class = false,
                _ => {}
            }
        }
        escaped = c == '\\' && !escaped;
    }
    out
}

/// Initializes `id` as a RegExp with this pattern and flags.
fn install(id: usize, pattern: String, flags: String, heap: &mut Heap) {
    // Source, flags and the flag booleans are accessors on RegExp.prototype;
    // an instance keeps only what those read.
    // `lastIndex` is writable only: not enumerable, not configurable.
    heap.define_own_data(id, "lastIndex", Value::Int(0), crate::runtime::heap::property_map::attr::WRITABLE);
    heap.set_prop(id, "__regexp_pattern", Value::String(JsStr::from(pattern)));
    heap.set_prop(id, "__regexp_flags", Value::String(JsStr::from(flags)));
}

/// Whether the object is a RegExp without the `g` flag.
pub(crate) fn lacks_global(id: usize, heap: &Heap) -> bool {
    source_of(&Value::Object(id), heap).is_some_and(|(_, _, flags)| !flags.contains('g'))
}

/// The pattern an instance was made from.
pub(crate) fn stored_pattern(id: usize, heap: &Heap) -> String {
    text_of(&heap.get_prop(id, "__regexp_pattern"))
}

/// The flags an instance was made with, as written.
pub(crate) fn stored_flags(id: usize, heap: &Heap) -> String {
    text_of(&heap.get_prop(id, "__regexp_flags"))
}

/// The `source` a RegExp instance reports: its pattern, escaped.
pub(crate) fn source_of_pattern(pattern: &str) -> String {
    escape_source(pattern)
}

/// The `flags` a RegExp instance reports: its flags in the spec's order.
pub(crate) fn canonical_flags(stored: &str) -> String {
    "dgimsuvy".chars().filter(|c| stored.contains(*c)).collect()
}

pub(crate) fn is_regexp_object(value: &Value, heap: &Heap) -> bool {
    source_of(value, heap).is_some()
}

/// `IsRegExp(value)`: `value[Symbol.match]` when defined, else whether it is a RegExp.
fn is_regexp(id: usize, heap: &Heap) -> bool {
    match heap.get_prop(id, "Symbol.match") {
        Value::Undefined => source_of(&Value::Object(id), heap).is_some(),
        Value::Null | Value::Bool(false) => false,
        Value::Int(n) => n != 0,
        Value::Number(n) => n != 0.0 && !n.is_nan(),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

pub fn create(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    // `RegExp(re)` without `new`, with no flags, returns `re` when `re.constructor === RegExp`.
    let called_without_new = !std::mem::take(&mut ctx.heap.constructing_builtin);
    if let Some(Value::Object(id)) = args.first()
        && called_without_new
        && args.get(1).is_none_or(|v| matches!(v, Value::Undefined))
        && is_regexp(*id, ctx.heap)
        && matches!(ctx.heap.get_prop(*id, "constructor"), Value::Object(c) if matches!(ctx.heap.intrinsic("RegExp"), Value::Object(r) if r == c))
    {
        return Ok(Value::Object(*id));
    }
    let flags_arg = args.get(1).filter(|v| !matches!(v, Value::Undefined));
    let (pattern, flags) = match source_of(args.first().unwrap_or(&Value::Undefined), ctx.heap) {
        Some((_, pattern, flags)) => (pattern, flags_arg.map(text_of).unwrap_or(flags)),
        None => (
            match args.first() {
                None | Some(Value::Undefined) => String::new(),
                Some(value) => text_of(value),
            },
            flags_arg.map(text_of).unwrap_or_default(),
        ),
    };
    compiled(&pattern, &flags, ctx.heap)?;
    let id = ctx.heap.alloc_regexp();
    install(id, pattern, flags, ctx.heap);
    Ok(Value::Object(id))
}

/// `RegExp.prototype.compile(pattern, flags)`.
pub fn recompile(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let Some(Value::Object(id)) = args.first() else {
        return Err(type_error(ctx.heap, "RegExp.prototype.compile called on incompatible receiver"));
    };
    let id = *id;
    let (pattern, flags) = match source_of(args.get(1).unwrap_or(&Value::Undefined), ctx.heap) {
        Some((_, pattern, flags)) => (pattern, flags),
        None => (
            args.get(1).filter(|v| !matches!(v, Value::Undefined)).map(text_of).unwrap_or_default(),
            args.get(2).filter(|v| !matches!(v, Value::Undefined)).map(text_of).unwrap_or_default(),
        ),
    };
    compiled(&pattern, &flags, ctx.heap)?;
    install(id, pattern, flags, ctx.heap);
    Ok(Value::Object(id))
}

fn last_index(id: usize, heap: &Heap) -> f64 {
    let n = to_number(&heap.get_prop(id, "lastIndex"));
    if n.is_nan() { 0.0 } else { n.trunc().clamp(0.0, 9007199254740991.0) }
}

/// `Set(regexp, "lastIndex", value, true)`.
fn set_last_index(id: usize, value: Value, heap: &mut Heap) -> Result<(), BuiltinError> {
    if heap.own_property_attrs(id, "lastIndex") != Some(crate::runtime::heap::property_map::attr::WRITABLE) {
        return Err(type_error(heap, "Cannot assign to read only property 'lastIndex' of a RegExp"));
    }
    heap.set_prop(id, "lastIndex", value);
    Ok(())
}

/// One `RegExpBuiltinExec`: honours and updates `lastIndex` for global
/// and sticky expressions. `read` is `lastIndex` as a number, when it was converted already.
fn exec_once(id: usize, regex: &Regex, input: &JsStr, text: &[char], read: Option<f64>, heap: &mut Heap) -> Result<Option<Captures>, BuiltinError> {
    let tracks = regex.flags.global || regex.flags.sticky;
    let wanted = read.unwrap_or_else(|| last_index(id, heap));
    let start = if tracks { wanted } else { 0.0 };
    if start > input.units() as f64 {
        if tracks {
            set_last_index(id, Value::Int(0), heap)?;
        }
        return Ok(None);
    }
    let start = from_units(input, text, start as usize, !regex.flags.unicode);
    match regex.exec_at(text, start) {
        Some(captures) => {
            if tracks {
                let end = captures[0].map(|(_, e)| e).unwrap_or(start);
                set_last_index(id, index_value(to_units(input, text, end)), heap)?;
            }
            Ok(Some(captures))
        }
        None => {
            if tracks {
                set_last_index(id, Value::Int(0), heap)?;
            }
            Ok(None)
        }
    }
}

fn span_text(text: &[char], span: Option<(usize, usize)>) -> Value {
    span.map(|(s, e)| Value::String(text[s..e].iter().collect::<String>().into())).unwrap_or(Value::Undefined)
}

/// The match array: captures, `index`, `input`, `groups` and, with the `d`
/// flag, `indices`.
fn match_array(text: &[char], input: &JsStr, captures: &Captures, regex: &Regex, heap: &mut Heap) -> Value {
    let id = heap.alloc_array();
    let values: Vec<Value> = captures.iter().map(|span| span_text(text, *span)).collect();
    heap.array_splice(id, values);
    let start = captures[0].map(|(s, _)| s).unwrap_or(0);
    heap.set_array_prop(id, "index", index_value(to_units(input, text, start)));
    heap.set_array_prop(id, "input", Value::String(input.clone()));
    let groups = groups_object(text, captures, regex, heap);
    heap.set_array_prop(id, "groups", groups);
    if regex.flags.has_indices {
        let indices = heap.alloc_array();
        let pairs: Vec<Value> = captures
            .iter()
            .map(|span| match span {
                Some((s, e)) => {
                    let pair = heap.alloc_array();
                    heap.array_splice(pair, vec![index_value(to_units(input, text, *s)), index_value(to_units(input, text, *e))]);
                    Value::Array(pair)
                }
                None => Value::Undefined,
            })
            .collect();
        heap.array_splice(indices, pairs);
        heap.set_array_prop(id, "indices", Value::Array(indices));
    }
    Value::Array(id)
}

fn groups_object(text: &[char], captures: &Captures, regex: &Regex, heap: &mut Heap) -> Value {
    if regex.names.is_empty() {
        return Value::Undefined;
    }
    let groups = heap.alloc_object_with_prototype(None);
    for (name, index) in &regex.names {
        heap.set_prop(groups, name, span_text(text, captures[*index]));
    }
    Value::Object(groups)
}

/// The RegExp object a method was called on, compiled.
fn receiver(args: &[Value], heap: &mut Heap, method: &str) -> Result<(usize, Rc<Regex>), BuiltinError> {
    match source_of(args.first().unwrap_or(&Value::Undefined), heap) {
        Some((id, pattern, flags)) => Ok((id, compiled(&pattern, &flags, heap)?)),
        None => Err(type_error(heap, &format!("RegExp.prototype.{method} called on incompatible receiver"))),
    }
}

pub fn exec(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (id, regex) = receiver(args, ctx.heap, "exec")?;
    let (input, text) = characters_of(args.get(1).unwrap_or(&Value::Undefined));
    let read = args.get(2).map(to_number);
    Ok(match exec_once(id, &regex, &input, &text, read, ctx.heap)? {
        Some(captures) => match_array(&text, &input, &captures, &regex, ctx.heap),
        None => Value::Null,
    })
}

pub fn test(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (id, regex) = receiver(args, ctx.heap, "test")?;
    let (input, text) = characters_of(args.get(1).unwrap_or(&Value::Undefined));
    let read = args.get(2).map(to_number);
    Ok(Value::Bool(exec_once(id, &regex, &input, &text, read, ctx.heap)?.is_some()))
}

/// Every match from the start, as `RegExp.prototype[Symbol.match]` and
/// `replace` with a global expression collect them. Resets `lastIndex`.
fn all_matches(id: usize, regex: &Regex, text: &[char], heap: &mut Heap) -> Vec<Captures> {
    let mut found = Vec::new();
    let mut at = 0;
    while at <= text.len() {
        let Some(captures) = regex.exec_at(text, at) else { break };
        let (start, end) = captures[0].unwrap_or((at, at));
        at = if end == start { end + 1 } else { end };
        found.push(captures);
        if regex.flags.sticky && found.last().and_then(|c| c[0]).is_some_and(|(s, _)| s != start) {
            break;
        }
    }
    heap.set_prop(id, "lastIndex", Value::Int(0));
    found
}

/// The RegExp to use for a `String` method's pattern argument: the argument
/// itself, or a new one compiled from its text.
fn pattern_regex(pattern: &Value, extra_flags: &str, heap: &mut Heap) -> Result<(usize, Rc<Regex>), BuiltinError> {
    if let Some((id, source, flags)) = source_of(pattern, heap) {
        return Ok((id, compiled(&source, &flags, heap)?));
    }
    let source = match pattern {
        Value::Undefined => String::new(),
        other => text_of(other),
    };
    let regex = compiled(&source, extra_flags, heap)?;
    let id = heap.alloc_regexp();
    install(id, source, extra_flags.to_string(), heap);
    Ok((id, regex))
}

/// `String.prototype.match`.
pub fn string_match(input: &Value, pattern: Option<&Value>, heap: &mut Heap) -> Result<Value, BuiltinError> {
    let (input, text) = characters_of(input);
    let (id, regex) = pattern_regex(pattern.unwrap_or(&Value::Undefined), "", heap)?;
    if !regex.flags.global {
        return Ok(match exec_once(id, &regex, &input, &text, None, heap)? {
            Some(captures) => match_array(&text, &input, &captures, &regex, heap),
            None => Value::Null,
        });
    }
    let found = all_matches(id, &regex, &text, heap);
    if found.is_empty() {
        return Ok(Value::Null);
    }
    let values = found.iter().map(|captures| span_text(&text, captures[0])).collect();
    let array = heap.alloc_array();
    heap.array_splice(array, values);
    Ok(Value::Array(array))
}

/// `String.prototype.matchAll`: an iterator over every match array.
pub fn string_match_all(input: &Value, pattern: Option<&Value>, heap: &mut Heap) -> Result<Value, BuiltinError> {
    let pattern = pattern.unwrap_or(&Value::Undefined);
    if let Some((_, _, flags)) = source_of(pattern, heap)
        && !flags.contains('g')
    {
        return Err(type_error(heap, "String.prototype.matchAll called with a non-global RegExp argument"));
    }
    let (input, text) = characters_of(input);
    let (id, regex) = pattern_regex(pattern, "g", heap)?;
    let found = all_matches(id, &regex, &text, heap);
    let values: Vec<Value> = found.iter().map(|captures| match_array(&text, &input, captures, &regex, heap)).collect();
    let array = heap.alloc_array();
    heap.array_splice(array, values);
    Ok(super::iterator::make(IteratorKind::RegExpString, Walk::Ready(array), Yields::Values, heap))
}

/// `String.prototype.search`.
pub fn string_search(input: &Value, pattern: Option<&Value>, heap: &mut Heap) -> Result<Value, BuiltinError> {
    let (input, text) = characters_of(input);
    let (_, regex) = pattern_regex(pattern.unwrap_or(&Value::Undefined), "", heap)?;
    Ok(match regex.exec_at(&text, 0) {
        Some(captures) => index_value(to_units(&input, &text, captures[0].map(|(s, _)| s).unwrap_or(0))),
        None => Value::Int(-1),
    })
}

/// The matches a `replace` acts on, with the names for `$<name>`.
struct Replacement {
    text: Rc<Vec<char>>,
    input: JsStr,
    matches: Vec<Captures>,
    regex: Option<Rc<Regex>>,
}

fn string_matches(text: &[char], needle: &str, all: bool) -> Vec<Captures> {
    let needle: Vec<char> = needle.chars().collect();
    let mut found = Vec::new();
    let mut at = 0;
    while at + needle.len() <= text.len() {
        if text[at..at + needle.len()] == needle[..] {
            found.push(vec![Some((at, at + needle.len()))]);
            if !all {
                break;
            }
            at += needle.len().max(1);
        } else {
            at += 1;
        }
    }
    found
}

fn replacement_matches(input: &Value, pattern: Option<&Value>, all: bool, heap: &mut Heap) -> Result<Replacement, BuiltinError> {
    let (input, text) = characters_of(input);
    let pattern = pattern.unwrap_or(&Value::Undefined);
    if let Some((id, source, flags)) = source_of(pattern, heap) {
        if all && !flags.contains('g') {
            return Err(type_error(heap, "replaceAll must be called with a global RegExp"));
        }
        let regex = compiled(&source, &flags, heap)?;
        let matches = if regex.flags.global { all_matches(id, &regex, &text, heap) } else { exec_once(id, &regex, &input, &text, None, heap)?.into_iter().collect() };
        return Ok(Replacement { text, input, matches, regex: Some(regex) });
    }
    let matches = string_matches(&text, &text_of(pattern), all);
    Ok(Replacement { text, input, matches, regex: None })
}

fn assemble(replacement: &Replacement, pieces: impl IntoIterator<Item = String>) -> String {
    let mut out = TextBuilder::default();
    let own = |from: usize, to: usize| replacement.text[from..to].iter().collect::<String>();
    let mut last = 0;
    for (captures, piece) in replacement.matches.iter().zip(pieces) {
        let (start, end) = captures[0].unwrap_or((last, last));
        out.push(&own(last, start));
        out.push(&piece);
        last = end;
        if out.is_full() {
            break;
        }
    }
    out.push(&own(last, replacement.text.len()));
    out.finish()
}

/// `String.prototype.replace` and `replaceAll`, and `RegExp.prototype[Symbol.replace]`.
pub(crate) fn replace_step(input: &Value, pattern: &Value, with: &Value, all: bool, heap: &mut Heap) -> native_call::NativeStep {
    let replacement = match replacement_matches(input, Some(pattern), all, heap) {
        Ok(replacement) => replacement,
        Err(BuiltinError::Throw(thrown)) => return native_call::NativeStep::Throw(thrown),
        Err(_) => return native_call::NativeStep::Done(Value::Undefined),
    };
    let with = with.clone();
    if !is_callable_value(&with, heap) {
        let template = text_of(&with);
        let names = replacement.regex.as_ref().map(|r| r.names.clone()).unwrap_or_default();
        // One at a time: together they may be far longer than any text.
        let pieces = replacement.matches.iter().map(|captures| regex_engine::expand_replacement(&template, &replacement.text, captures, &names));
        return native_call::NativeStep::Done(Value::String(JsStr::from(assemble(&replacement, pieces))));
    }
    Replacing { replacement: Rc::new(replacement), callee: with, index: 0, pieces: Vec::new(), converting: false }.next(heap)
}

/// A `replace` that calls a function for each match, and converts what it returns.
struct Replacing {
    replacement: Rc<Replacement>,
    callee: Value,
    index: usize,
    pieces: Vec<String>,
    converting: bool,
}

impl Replacing {
    fn next(self, heap: &mut Heap) -> native_call::NativeStep {
        let Some(captures) = self.replacement.matches.get(self.index) else {
            let text = assemble(&self.replacement, self.pieces);
            return native_call::NativeStep::Done(Value::String(JsStr::from(text)));
        };
        let r = &self.replacement;
        let mut args: Vec<Value> = captures.iter().map(|span| span_text(&r.text, *span)).collect();
        args.push(index_value(to_units(&r.input, &r.text, captures[0].map(|(s, _)| s).unwrap_or(0))));
        args.push(Value::String(r.input.clone()));
        if let Some(regex) = &r.regex
            && !regex.names.is_empty()
        {
            args.push(groups_object(&r.text, captures, regex, heap));
        }
        native_call::NativeStep::Repeat { callee: self.callee.clone(), this_arg: Value::Undefined, args, then: Box::new(self) }
    }

    fn piece(mut self: Box<Self>, primitive: Value, heap: &mut Heap) -> native_call::NativeStep {
        if matches!(primitive, Value::Symbol(_)) {
            return native_call::NativeStep::Throw(error::type_error(&[Value::String(JsStr::from("Cannot convert a Symbol value to a string".to_string()))], heap));
        }
        self.pieces.push(match &primitive {
            Value::BigInt(digits) => digits.to_string(),
            other => text_of(other),
        });
        self.index += 1;
        self.converting = false;
        (*self).next(heap)
    }
}

impl native_call::Turns for Replacing {
    fn turn(mut self: Box<Self>, result: Value, heap: &mut Heap) -> native_call::NativeStep {
        if !self.converting && native_call::is_object(&result) && native_call::needs_to_primitive(&result, heap) {
            self.converting = true;
            return native_call::to_primitive_then(result, native_call::Hint::String, heap, self);
        }
        self.piece(result, heap)
    }

    fn held(&self, out: &mut Vec<Value>) -> bool {
        out.push(self.callee.clone());
        true
    }
}

/// A new RegExp from `pattern` (`undefined` is the empty one) with these flags.
pub(crate) fn regexp_of(pattern: &Value, flags: &str, heap: &mut Heap) -> Result<Value, BuiltinError> {
    pattern_regex(pattern, flags, heap).map(|(id, _)| Value::Object(id))
}

/// `String.prototype.split` with a RegExp separator: captures are spliced
/// into the result.
pub fn string_split(input: &Value, separator: &Value, limit: Option<&Value>, heap: &mut Heap) -> Result<Value, BuiltinError> {
    let (input, text) = characters_of(input);
    let limit = match limit {
        None | Some(Value::Undefined) => u32::MAX as usize,
        Some(value) => (to_number(value) as i64).rem_euclid(1 << 32) as usize,
    };
    let mut out: Vec<Value> = Vec::new();
    if limit == 0 {
        let array = heap.alloc_array();
        return Ok(Value::Array(array));
    }
    let (_, regex) = pattern_regex(separator, "", heap)?;
    if text.is_empty() {
        // An empty input splits into nothing only when the separator
        // matches the empty string.
        if regex.exec_at(&text, 0).is_none() {
            out.push(Value::String(JsStr::from(String::new())));
        }
        let array = heap.alloc_array();
        heap.array_splice(array, out);
        return Ok(Value::Array(array));
    }
    let mut last = 0;
    let mut at = 0;
    while at < text.len() {
        let Some(captures) = regex.exec_at(&text, at) else { break };
        let (start, end) = captures[0].unwrap_or((at, at));
        if start >= text.len() {
            break;
        }
        // A match ending where the last piece ended splits nothing.
        if end == last {
            at = start + 1;
            continue;
        }
        out.push(Value::String(text[last..start].iter().collect::<String>().into()));
        if out.len() >= limit {
            break;
        }
        for span in &captures[1..] {
            out.push(span_text(&text, *span));
            if out.len() >= limit {
                break;
            }
        }
        if out.len() >= limit {
            break;
        }
        last = end;
        at = if end == start { end + 1 } else { end };
    }
    if out.len() < limit {
        out.push(Value::String(text[last..].iter().collect::<String>().into()));
    }
    let array = heap.alloc_array();
    heap.array_splice(array, out);
    Ok(Value::Array(array))
}

/// `RegExp.prototype.toString`: `/source/flags`.
pub fn to_string(args: &[Value], heap: &mut Heap) -> Value {
    let Some(Value::Object(id)) = args.first() else {
        return Value::String(JsStr::from("/(?:)/".to_string()));
    };
    let pattern = text_of(&heap.get_prop(*id, "__regexp_pattern"));
    let stored = text_of(&heap.get_prop(*id, "__regexp_flags"));
    Value::String(JsStr::from(format!("/{}/{}", source_of_pattern(&pattern), canonical_flags(&stored))))
}
