//! Everything that runs a regular expression: `RegExp` construction,
//! `exec`/`test`, and the `String` methods `match`, `matchAll`, `search`,
//! `replace`, `replaceAll` and `split`. Positions are UTF-16 indices.
//! Function replacers are called through [`native_call`](super::native_call).
use super::iterator::{IteratorKind, Walk, Yields};
use crate::runtime::js_str::{JsStr, TextBuilder};

use std::rc::Rc;

use super::native_call;
use super::{BuiltinContext, BuiltinError, error, is_callable_value, to_number};
use crate::runtime::regex::{self, Captures, Regex, Subject};
use crate::runtime::{Heap, Value};

fn syntax_error(heap: &mut Heap, message: String) -> BuiltinError {
    BuiltinError::Throw(error::syntax_error(&[Value::String(JsStr::from(message))], heap))
}

pub(crate) fn type_error(heap: &mut Heap, message: &str) -> BuiltinError {
    BuiltinError::Throw(error::type_error(&[Value::String(JsStr::from(message.to_string()))], heap))
}

fn text_of(value: &Value) -> JsStr {
    value.text()
}

thread_local! {
    /// The last text matched and its units: a tokenizer runs `exec` on one text over
    /// and over, and widening it each time makes that quadratic.
    static LAST_TEXT: std::cell::RefCell<Option<(JsStr, Rc<Vec<u16>>)>> = const { std::cell::RefCell::new(None) };
}

/// A text to run a pattern on: an ASCII one as it is, another as its UTF-16 units.
struct Text {
    input: JsStr,
    units: Option<Rc<Vec<u16>>>,
}

impl Text {
    fn of(value: &Value) -> Text {
        let input = text_of(value);
        if input.is_ascii() {
            return Text { input, units: None };
        }
        if input.as_str().len() < 32 {
            let units = Some(Rc::new(input.to_units()));
            return Text { input, units };
        }
        let units = LAST_TEXT.with(|cell| {
            let mut last = cell.borrow_mut();
            if let Some((known, units)) = last.as_ref()
                && JsStr::ptr_eq(known, &input)
            {
                return units.clone();
            }
            let units = Rc::new(input.to_units());
            *last = Some((input.clone(), units.clone()));
            units
        });
        Text { input, units: Some(units) }
    }

    fn subject(&self) -> Subject<'_> {
        match &self.units {
            None => Subject::Ascii(self.input.as_bytes()),
            Some(units) => Subject::Units(units),
        }
    }

    fn len(&self) -> usize {
        self.input.units()
    }

    fn slice(&self, from: usize, to: usize) -> JsStr {
        self.input.slice_units(from, to)
    }

    fn push(&self, out: &mut TextBuilder, from: usize, to: usize) {
        if from >= to {
            return;
        }
        if self.input.is_ascii() {
            out.push(&self.input.as_str()[from..to]);
        } else {
            out.push_js(&self.slice(from, to));
        }
    }
}

/// The index after the character at `at`: past a whole pair with the `u` and `v` flags.
fn advance(text: &Text, at: usize, unicode: bool) -> usize {
    match (&text.units, unicode) {
        (Some(units), true) if (0xD800..0xDC00).contains(&units.get(at).copied().unwrap_or(0)) && units.get(at + 1).is_some_and(|low| (0xDC00..0xE000).contains(low)) => at + 2,
        _ => at + 1,
    }
}

fn index_value(index: usize) -> Value {
    i32::try_from(index).map(Value::Int).unwrap_or(Value::Number(index as f64))
}

/// The pattern and flags of a RegExp object, when `value` is one.
fn source_of(value: &Value, heap: &Heap) -> Option<(usize, JsStr, String)> {
    let Value::Object(id) = value else { return None };
    if !heap.object_has_own_property(*id, "__regexp_pattern") {
        return None;
    }
    match (heap.get_prop(*id, "__regexp_pattern"), heap.get_prop(*id, "__regexp_flags")) {
        (Value::String(pattern), Value::String(flags)) => Some((*id, pattern, flags.to_string())),
        (Value::String(pattern), _) => Some((*id, pattern, String::new())),
        _ => None,
    }
}

fn compiled(pattern: &JsStr, flags: &str, heap: &mut Heap) -> Result<Rc<Regex>, BuiltinError> {
    regex::compile(pattern, flags).map_err(|message| syntax_error(heap, message))
}

/// `source` as a literal would spell it: unescaped `/` outside classes and
/// line terminators escaped.
fn escape_source(pattern: &JsStr) -> JsStr {
    if pattern.units() == 0 {
        return JsStr::from("(?:)");
    }
    let mut out = TextBuilder::default();
    let (mut escaped, mut in_class) = (false, false);
    for point in pattern.to_code_points() {
        let c = char::from_u32(point).unwrap_or('\0');
        match c {
            '/' if !escaped && !in_class => out.push("\\/"),
            '\n' | '\r' | '\u{2028}' | '\u{2029}' => {
                let name = match c {
                    '\n' => "n",
                    '\r' => "r",
                    '\u{2028}' => "u2028",
                    _ => "u2029",
                };
                if !escaped {
                    out.push("\\");
                }
                out.push(name);
            }
            _ if (0xD800..0xE000).contains(&point) => out.push_unit(point as u16),
            _ => out.push(c.encode_utf8(&mut [0; 4])),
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
    out.finish_js()
}

/// Initializes `id` as a RegExp with this pattern and flags.
fn install(id: usize, pattern: JsStr, flags: String, heap: &mut Heap) {
    // Source, flags and the flag booleans are accessors on RegExp.prototype;
    // an instance keeps only what those read.
    // `lastIndex` is writable only: not enumerable, not configurable.
    heap.define_own_data(id, "lastIndex", Value::Int(0), crate::runtime::heap::property_map::attr::WRITABLE);
    heap.set_prop(id, "__regexp_pattern", Value::String(pattern));
    heap.set_prop(id, "__regexp_flags", Value::String(JsStr::from(flags)));
}

/// Whether the object is a RegExp without the `g` flag.
pub(crate) fn lacks_global(id: usize, heap: &Heap) -> bool {
    source_of(&Value::Object(id), heap).is_some_and(|(_, _, flags)| !flags.contains('g'))
}

/// The pattern an instance was made from.
pub(crate) fn stored_pattern(id: usize, heap: &Heap) -> JsStr {
    text_of(&heap.get_prop(id, "__regexp_pattern"))
}

/// The flags an instance was made with, as written.
pub(crate) fn stored_flags(id: usize, heap: &Heap) -> String {
    text_of(&heap.get_prop(id, "__regexp_flags")).to_string()
}

/// The `source` a RegExp instance reports: its pattern, escaped.
pub(crate) fn source_of_pattern(pattern: &JsStr) -> JsStr {
    escape_source(pattern)
}

/// The `flags` a RegExp instance reports: its flags in the spec's order.
pub(crate) fn canonical_flags(stored: &str) -> String {
    "dgimsuvy".chars().filter(|c| stored.contains(*c)).collect()
}

pub(crate) fn is_regexp_object(value: &Value, heap: &Heap) -> bool {
    source_of(value, heap).is_some()
}

/// A new RegExp for `pattern` and `flags`, which are text already.
pub(crate) fn construct_from(pattern: JsStr, flags: String, heap: &mut Heap) -> Result<Value, BuiltinError> {
    compiled(&pattern, &flags, heap)?;
    let id = heap.alloc_regexp();
    install(id, pattern, flags, heap);
    Ok(Value::Object(id))
}

/// Gives the RegExp `id` a new pattern and flags (`compile`).
pub(crate) fn reinitialize(id: usize, pattern: JsStr, flags: String, heap: &mut Heap) -> Result<Value, BuiltinError> {
    compiled(&pattern, &flags, heap)?;
    heap.set_prop(id, "__regexp_pattern", Value::String(pattern));
    heap.set_prop(id, "__regexp_flags", Value::String(JsStr::from(flags)));
    set_last_index(id, Value::Int(0), heap)?;
    Ok(Value::Object(id))
}

/// The pattern and flags a RegExp object was made from.
pub(crate) fn origin_of(value: &Value, heap: &Heap) -> Option<(JsStr, String)> {
    source_of(value, heap).map(|(_, pattern, flags)| (pattern, flags))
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
fn exec_once(id: usize, regex: &Regex, text: &Text, read: Option<f64>, heap: &mut Heap) -> Result<Option<Captures>, BuiltinError> {
    let tracks = regex.flags.global || regex.flags.sticky;
    let wanted = read.unwrap_or_else(|| last_index(id, heap));
    let start = if tracks { wanted } else { 0.0 };
    if start > text.len() as f64 {
        if tracks {
            set_last_index(id, Value::Int(0), heap)?;
        }
        return Ok(None);
    }
    let start = start as usize;
    match regex.exec_at(text.subject(), start) {
        Some(captures) => {
            super::regexp_legacy::matched(id, &text.input, &captures, heap);
            if tracks {
                let end = captures[0].map(|(_, e)| e).unwrap_or(start);
                set_last_index(id, index_value(end), heap)?;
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

fn span_text(text: &Text, span: Option<(usize, usize)>) -> Value {
    span.map(|(s, e)| Value::String(text.slice(s, e))).unwrap_or(Value::Undefined)
}

/// The match array: captures, `index`, `input`, `groups` and, with the `d`
/// flag, `indices`.
fn match_array(text: &Text, captures: &Captures, regex: &Regex, heap: &mut Heap) -> Value {
    let id = heap.alloc_array();
    let values: Vec<Value> = captures.iter().map(|span| span_text(text, *span)).collect();
    heap.array_splice(id, values);
    let start = captures[0].map(|(s, _)| s).unwrap_or(0);
    heap.set_array_prop(id, "index", index_value(start));
    heap.set_array_prop(id, "input", Value::String(text.input.clone()));
    let groups = groups_object(text, captures, regex, heap);
    heap.set_array_prop(id, "groups", groups);
    if regex.flags.has_indices {
        let indices = heap.alloc_array();
        let pairs: Vec<Value> = captures
            .iter()
            .map(|span| match span {
                Some((s, e)) => {
                    let pair = heap.alloc_array();
                    heap.array_splice(pair, vec![index_value(*s), index_value(*e)]);
                    Value::Array(pair)
                }
                None => Value::Undefined,
            })
            .collect();
        let groups = if regex.names.is_empty() {
            Value::Undefined
        } else {
            let groups = heap.alloc_object_with_prototype(None);
            for (name, index) in regex::named_groups(&regex.names, captures) {
                heap.set_prop(groups, name, pairs[index].clone());
            }
            Value::Object(groups)
        };
        heap.array_splice(indices, pairs);
        heap.set_array_prop(indices, "groups", groups);
        heap.set_array_prop(id, "indices", Value::Array(indices));
    }
    Value::Array(id)
}

fn groups_object(text: &Text, captures: &Captures, regex: &Regex, heap: &mut Heap) -> Value {
    if regex.names.is_empty() {
        return Value::Undefined;
    }
    let groups = heap.alloc_object_with_prototype(None);
    for (name, index) in regex::named_groups(&regex.names, captures) {
        heap.set_prop(groups, name, span_text(text, captures[index]));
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
    let text = Text::of(args.get(1).unwrap_or(&Value::Undefined));
    let read = args.get(2).map(to_number);
    Ok(match exec_once(id, &regex, &text, read, ctx.heap)? {
        Some(captures) => match_array(&text, &captures, &regex, ctx.heap),
        None => Value::Null,
    })
}

pub fn test(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let (id, regex) = receiver(args, ctx.heap, "test")?;
    let text = Text::of(args.get(1).unwrap_or(&Value::Undefined));
    let read = args.get(2).map(to_number);
    Ok(Value::Bool(exec_once(id, &regex, &text, read, ctx.heap)?.is_some()))
}

/// Every match from the start, as `RegExp.prototype[Symbol.match]` and
/// `replace` with a global expression collect them. Resets `lastIndex`.
fn all_matches(id: usize, regex: &Regex, text: &Text, heap: &mut Heap) -> Vec<Captures> {
    let mut found = Vec::new();
    let mut at = 0;
    while at <= text.len() {
        let Some(captures) = regex.exec_at(text.subject(), at) else { break };
        let (start, end) = captures[0].unwrap_or((at, at));
        at = if end == start { advance(text, end, regex.flags.unicode) } else { end };
        found.push(captures);
        if regex.flags.sticky && found.last().and_then(|c| c[0]).is_some_and(|(s, _)| s != start) {
            break;
        }
    }
    heap.set_prop(id, "lastIndex", Value::Int(0));
    if let Some(last) = found.last() {
        super::regexp_legacy::matched(id, &text.input, last, heap);
    }
    found
}

/// The RegExp to use for a `String` method's pattern argument: the argument
/// itself, or a new one compiled from its text.
fn pattern_regex(pattern: &Value, extra_flags: &str, heap: &mut Heap) -> Result<(usize, Rc<Regex>), BuiltinError> {
    if let Some((id, source, flags)) = source_of(pattern, heap) {
        return Ok((id, compiled(&source, &flags, heap)?));
    }
    let source = match pattern {
        Value::Undefined => JsStr::default(),
        other => text_of(other),
    };
    let regex = compiled(&source, extra_flags, heap)?;
    let id = heap.alloc_regexp();
    install(id, source, extra_flags.to_string(), heap);
    Ok((id, regex))
}

/// `String.prototype.match`.
pub fn string_match(input: &Value, pattern: Option<&Value>, heap: &mut Heap) -> Result<Value, BuiltinError> {
    let text = Text::of(input);
    let (id, regex) = pattern_regex(pattern.unwrap_or(&Value::Undefined), "", heap)?;
    if !regex.flags.global {
        return Ok(match exec_once(id, &regex, &text, None, heap)? {
            Some(captures) => match_array(&text, &captures, &regex, heap),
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
    let text = text_of(input);
    let from = source_of(pattern, heap).map(|(id, _, _)| heap.get_prop(id, "lastIndex"));
    let (_, regex) = pattern_regex(pattern, "g", heap)?;
    let matcher = heap.alloc_regexp();
    let (source, flags) = match source_of(pattern, heap) {
        Some((_, source, flags)) => (source, flags),
        None => (match pattern { Value::Undefined => JsStr::default(), other => text_of(other) }, "g".to_string()),
    };
    install(matcher, source, flags, heap);
    if let Some(from) = from {
        heap.set_prop(matcher, "lastIndex", Value::Int(last_index_of(&from) as i32));
    }
    let walk = Walk::Matches { matcher, text, global: regex.flags.global, unicode: regex.flags.unicode };
    Ok(super::iterator::make(IteratorKind::RegExpString, walk, Yields::Values, heap))
}

/// The next match of a `matchAll` iterator over a plain RegExp, or `None` at the end.
pub(crate) fn match_next(matcher: usize, text: &JsStr, global: bool, unicode: bool, heap: &mut Heap) -> Result<Option<Value>, BuiltinError> {
    let Some((_, source, flags)) = source_of(&Value::Object(matcher), heap) else { return Ok(None) };
    let regex = compiled(&source, &flags, heap)?;
    let text = Text::of(&Value::String(text.clone()));
    let Some(captures) = exec_once(matcher, &regex, &text, None, heap)? else { return Ok(None) };
    if global && captures[0].is_some_and(|(from, to)| from == to) {
        let at = advance(&text, last_index(matcher, heap) as usize, unicode);
        set_last_index(matcher, index_value(at), heap)?;
    }
    Ok(Some(match_array(&text, &captures, &regex, heap)))
}

fn last_index_of(value: &Value) -> f64 {
    let n = to_number(value);
    if n.is_nan() { 0.0 } else { n.trunc().clamp(0.0, 2147483647.0) }
}

/// `String.prototype.search`.
pub fn string_search(input: &Value, pattern: Option<&Value>, heap: &mut Heap) -> Result<Value, BuiltinError> {
    let text = Text::of(input);
    let (id, regex) = pattern_regex(pattern.unwrap_or(&Value::Undefined), "", heap)?;
    Ok(match regex.exec_at(text.subject(), 0) {
        Some(captures) => {
            super::regexp_legacy::matched(id, &text.input, &captures, heap);
            index_value(captures[0].map(|(s, _)| s).unwrap_or(0))
        }
        None => Value::Int(-1),
    })
}

/// The matches a `replace` acts on, with the names for `$<name>`.
struct Replacement {
    text: Text,
    matches: Vec<Captures>,
    regex: Option<Rc<Regex>>,
}

fn string_matches(text: &JsStr, needle: &JsStr, all: bool) -> Vec<Captures> {
    let mut found = Vec::new();
    let mut at = 0;
    while at <= text.units() {
        let Some(index) = text.find_units(needle, at) else { break };
        found.push(vec![Some((index, index + needle.units()))]);
        if !all {
            break;
        }
        at = index + needle.units().max(1);
    }
    found
}

fn replacement_matches(input: &Value, pattern: Option<&Value>, all: bool, heap: &mut Heap) -> Result<Replacement, BuiltinError> {
    let text = Text::of(input);
    let pattern = pattern.unwrap_or(&Value::Undefined);
    if let Some((id, source, flags)) = source_of(pattern, heap) {
        if all && !flags.contains('g') {
            return Err(type_error(heap, "replaceAll must be called with a global RegExp"));
        }
        let regex = compiled(&source, &flags, heap)?;
        let matches = if regex.flags.global { all_matches(id, &regex, &text, heap) } else { exec_once(id, &regex, &text, None, heap)?.into_iter().collect() };
        return Ok(Replacement { text, matches, regex: Some(regex) });
    }
    let matches = string_matches(&text.input, &text_of(pattern), all);
    Ok(Replacement { text, matches, regex: None })
}

fn assemble(replacement: &Replacement, pieces: impl IntoIterator<Item = JsStr>) -> JsStr {
    let mut out = TextBuilder::default();
    let text = &replacement.text;
    let mut last = 0;
    for (captures, piece) in replacement.matches.iter().zip(pieces) {
        let (start, end) = captures[0].unwrap_or((last, last));
        text.push(&mut out, last, start);
        out.push_js(&piece);
        last = end;
        if out.is_full() {
            break;
        }
    }
    text.push(&mut out, last, text.len());
    out.finish_js()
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
        let pieces = replacement.matches.iter().map(|captures| regex::expand_replacement(&template, &replacement.text.input, captures, &names));
        return native_call::NativeStep::Done(Value::String(assemble(&replacement, pieces)));
    }
    Replacing { replacement: Rc::new(replacement), callee: with, index: 0, pieces: Vec::new(), converting: false }.next(heap)
}

/// A `replace` that calls a function for each match, and converts what it returns.
struct Replacing {
    replacement: Rc<Replacement>,
    callee: Value,
    index: usize,
    pieces: Vec<JsStr>,
    converting: bool,
}

impl Replacing {
    fn next(self, heap: &mut Heap) -> native_call::NativeStep {
        let Some(captures) = self.replacement.matches.get(self.index) else {
            let text = assemble(&self.replacement, self.pieces);
            return native_call::NativeStep::Done(Value::String(text));
        };
        let r = &self.replacement;
        let mut args: Vec<Value> = captures.iter().map(|span| span_text(&r.text, *span)).collect();
        args.push(index_value(captures[0].map(|(s, _)| s).unwrap_or(0)));
        args.push(Value::String(r.text.input.clone()));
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
        self.pieces.push(text_of(&primitive));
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
    let text = Text::of(input);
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
    if text.len() == 0 {
        // An empty input splits into nothing only when the separator
        // matches the empty string.
        if regex.search_from(text.subject(), 0).is_none() {
            out.push(Value::String(JsStr::default()));
        }
        let array = heap.alloc_array();
        heap.array_splice(array, out);
        return Ok(Value::Array(array));
    }
    let unicode = regex.flags.unicode;
    let mut last = 0;
    let mut at = 0;
    while at < text.len() {
        let Some(captures) = regex.search_from(text.subject(), at) else { break };
        let (start, end) = captures[0].unwrap_or((at, at));
        if start >= text.len() {
            break;
        }
        // A match ending where the last piece ended splits nothing.
        if end == last {
            at = advance(&text, start, unicode);
            continue;
        }
        out.push(Value::String(text.slice(last, start)));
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
        at = if end == start { advance(&text, end, unicode) } else { end };
    }
    if out.len() < limit {
        out.push(Value::String(text.slice(last, text.len())));
    }
    let array = heap.alloc_array();
    heap.array_splice(array, out);
    Ok(Value::Array(array))
}

/// `RegExp.prototype.toString`: `/source/flags`.
pub fn to_string(args: &[Value], heap: &mut Heap) -> Value {
    let Some(Value::Object(id)) = args.first() else {
        return Value::String(JsStr::from("/(?:)/"));
    };
    let pattern = text_of(&heap.get_prop(*id, "__regexp_pattern"));
    let stored = text_of(&heap.get_prop(*id, "__regexp_flags")).to_string();
    let mut out = TextBuilder::default();
    out.push("/");
    out.push_js(&source_of_pattern(&pattern));
    out.push("/");
    out.push(&canonical_flags(&stored));
    Value::String(out.finish_js())
}
