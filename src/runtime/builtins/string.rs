use crate::runtime::JsStr;
use super::{BuiltinContext, BuiltinError, to_number, to_prop_key};
use crate::runtime::{Heap, Value};

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("&quot;"),
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
    out
}

fn string_html_receiver(args: &[Value]) -> JsStr {
    match args.first() {
        Some(Value::String(text)) => text.clone(),
        other => other.map(to_prop_key).unwrap_or_default().into(),
    }
}

/// `__liora_template(place)`: the strings of the tagged template at `place`, once it has run;
/// `__liora_template(place, strings, raw)` makes them.
pub fn template_strings(args: &[Value], heap: &mut Heap) -> Value {
    let Some(Value::Int(place)) = args.first() else { return Value::Undefined };
    let place = *place as i64;
    if let (Some(Value::Array(strings)), Some(raw)) = (args.get(1), args.get(2)) {
        heap.set_array_prop(*strings, "raw", raw.clone());
        heap.template_strings.insert(place, Value::Array(*strings));
    }
    heap.template_strings.get(&place).cloned().unwrap_or(Value::Undefined)
}

pub fn string(args: &[Value], heap: &mut Heap) -> Value {
    let arg = match args.first() {
        Some(Value::BigInt(digits)) => digits.to_string(),
        Some(Value::Symbol(id)) => match heap.symbol_description(*id) {
            Some(description) => format!("Symbol({})", description),
            None => "Symbol()".to_string(),
        },
        Some(value) => value.to_string(),
        None => String::new(),
    };
    Value::String(JsStr::from(arg))
}

pub fn includes(args: &[Value], _heap: &mut Heap) -> Value {
    let s = this_text(args);
    let from = search_position(args, s.units(), 0);
    Value::Bool(s.find_units(&needle(args), from).is_some())
}

pub fn trim(args: &[Value], _heap: &mut Heap) -> Value {
    let s = this_text(args);
    Value::String(JsStr::from(s.trim_matches(super::regex_engine::is_space).to_string()))
}

pub fn to_lower_case(args: &[Value], _heap: &mut Heap) -> Value {
    let s = this_text(args);
    Value::String(JsStr::from(s.to_lowercase()))
}

pub fn to_upper_case(args: &[Value], _heap: &mut Heap) -> Value {
    let s = this_text(args);
    Value::String(JsStr::from(s.to_uppercase()))
}

pub fn starts_with(args: &[Value], _heap: &mut Heap) -> Value {
    let s = this_text(args);
    let from = search_position(args, s.units(), 0);
    let needle = needle(args);
    Value::Bool(if from == 0 { s.starts_with(needle.as_str()) } else { s.slice_units(from, from + needle.units()) == needle })
}

pub fn ends_with(args: &[Value], _heap: &mut Heap) -> Value {
    let s = this_text(args);
    let end = match args.get(2) {
        None | Some(Value::Undefined) => s.units(),
        Some(_) => search_position(args, s.units(), 0),
    };
    let needle = needle(args);
    Value::Bool(end >= needle.units() && s.slice_units(end - needle.units(), end) == needle)
}

pub fn pad_start(args: &[Value], _heap: &mut Heap) -> Value {
    let s = this_text(args);
    let padding = padding(args, &s);
    Value::String(padding.append(&s))
}

/// What `padStart` and `padEnd` add to reach the asked length.
fn padding(args: &[Value], text: &JsStr) -> JsStr {
    let wanted = args.get(1).map(to_number).filter(|n| *n > 0.0).map_or(0, |n| n as usize);
    let unit = match args.get(2) {
        None | Some(Value::Undefined) => JsStr::from(" "),
        Some(value) => text_of(value),
    };
    let missing = wanted.saturating_sub(text.units());
    if missing == 0 || unit.is_empty() {
        return JsStr::default();
    }
    unit.repeat(missing.div_ceil(unit.units())).slice_units(0, missing)
}

pub fn pad_end(args: &[Value], _heap: &mut Heap) -> Value {
    let s = this_text(args);
    let padding = padding(args, &s);
    Value::String(s.append(&padding))
}

pub fn repeat(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let s = this_text(args);
    let count = match args.get(1) {
        Some(v) => super::to_number(v),
        None => 0.0,
    };
    if count <= -1.0 || count.is_infinite() {
        let message = Value::String("Invalid count value".into());
        return Err(BuiltinError::Throw(super::error::range_error(&[message], ctx.heap)));
    }
    Ok(Value::String(s.repeat(count as usize)))
}

pub fn from_char_code(args: &[Value], _heap: &mut Heap) -> Value {
    if let [Value::Int(code @ 0..=127)] = args {
        return Value::String(JsStr::of_ascii(*code as u8));
    }
    let units = args.iter().map(|v| {
        let n = super::to_number(v);
        if n.is_finite() { (n.trunc() % 65536.0) as i32 as u16 } else { 0 }
    });
    let s: String = char::decode_utf16(units).map(|unit| unit.unwrap_or('\u{FFFD}')).collect();
    Value::String(JsStr::from(s))
}

/// Calls a pattern's `Symbol.replace`, `Symbol.match`, ... method: the native ones at once,
/// anything else through the VM.
fn call_hook(callee: Value, this_arg: Value, args: Vec<Value>, ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    if let Value::Builtin(id) = callee {
        let mut all = Vec::with_capacity(args.len() + 1);
        all.push(this_arg);
        all.extend(args);
        return super::dispatch(id, &all, ctx);
    }
    Err(BuiltinError::Invoke { callee, this_arg, args, new_object: None })
}

fn match_impl(receiver: &Value, regexp: Option<&Value>, heap: &mut Heap) -> Result<Value, BuiltinError> {
    super::regexp_ops::string_match(receiver, regexp, heap)
}

pub fn match_throwing(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let receiver = args.first().cloned().unwrap_or(Value::Undefined);
    let regexp_val = args.get(1);
    if let Some(Value::Object(reg_id)) = regexp_val {
        let matcher = ctx.heap.get_prop(*reg_id, "Symbol.match");
        let callable = matches!(
            matcher,
            Value::Function(_)
                | Value::DynamicFunction(_)
                | Value::Builtin(_)
                | Value::BoundBuiltin(_, _, _)
                | Value::BoundFunction(_)
        );
        if !matches!(matcher, Value::Undefined) && callable {
            return call_hook(matcher, Value::Object(*reg_id), vec![receiver], ctx);
        }
    }
    match_impl(&receiver, regexp_val, ctx.heap)
}

pub fn match_all_throwing(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let receiver = args.first().cloned().unwrap_or(Value::Undefined);
    let regexp_val = args.get(1);
    if let Some(Value::Object(reg_id)) = regexp_val {
        if super::regexp_ops::lacks_global(*reg_id, ctx.heap) {
            return Err(BuiltinError::Throw(super::error::type_error(
                &[Value::String(JsStr::from("String.prototype.matchAll called with a non-global RegExp argument"))],
                ctx.heap,
            )));
        }
        let matcher = ctx.heap.get_prop(*reg_id, "Symbol.matchAll");
        let callable = matches!(
            matcher,
            Value::Function(_)
                | Value::DynamicFunction(_)
                | Value::Builtin(_)
                | Value::BoundBuiltin(_, _, _)
                | Value::BoundFunction(_)
        );
        if !matches!(matcher, Value::Undefined) && callable {
            return call_hook(matcher, Value::Object(*reg_id), vec![receiver], ctx);
        }
    }
    super::regexp_ops::string_match_all(&receiver, regexp_val, ctx.heap)
}

fn search_impl(receiver: &Value, regexp: Option<&Value>, heap: &mut Heap) -> Result<Value, BuiltinError> {
    super::regexp_ops::string_search(receiver, regexp, heap)
}

pub fn search_throwing(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let receiver = args.first().cloned().unwrap_or(Value::Undefined);
    let regexp_val = args.get(1);
    if let Some(Value::Object(reg_id)) = regexp_val {
        let searcher = ctx.heap.get_prop(*reg_id, "Symbol.search");
        let callable = matches!(
            searcher,
            Value::Function(_)
                | Value::DynamicFunction(_)
                | Value::Builtin(_)
                | Value::BoundBuiltin(_, _, _)
                | Value::BoundFunction(_)
        );
        if !matches!(searcher, Value::Undefined) && callable {
            return call_hook(searcher, Value::Object(*reg_id), vec![receiver], ctx);
        }
    }
    search_impl(&receiver, regexp_val, ctx.heap)
}

fn replace_impl(receiver: &Value, search_val: Option<&Value>, replace_val: Option<&Value>, heap: &mut Heap) -> Result<Value, BuiltinError> {
    super::regexp_ops::string_replace(receiver, search_val, replace_val, false, heap)
}

fn replace_all_impl(receiver: &Value, search_val: Option<&Value>, replace_val: Option<&Value>, heap: &mut Heap) -> Result<Value, BuiltinError> {
    super::regexp_ops::string_replace(receiver, search_val, replace_val, true, heap)
}

pub fn replace_all_throwing(
    args: &[Value],
    ctx: &mut BuiltinContext,
) -> Result<Value, BuiltinError> {
    let receiver = args.first().cloned().unwrap_or(Value::Undefined);
    let search_val = args.get(1);
    let replace_val = args.get(2).cloned();
    if let Some(Value::Object(search_id)) = search_val {
        if super::regexp_ops::lacks_global(*search_id, ctx.heap) {
            return Err(BuiltinError::Throw(super::error::type_error(
                &[Value::String(JsStr::from("replaceAll must be called with a global RegExp"))],
                ctx.heap,
            )));
        }
        let replacer = ctx.heap.get_prop(*search_id, "Symbol.replace");
        let callable = matches!(
            replacer,
            Value::Function(_)
                | Value::DynamicFunction(_)
                | Value::Builtin(_)
                | Value::BoundBuiltin(_, _, _)
                | Value::BoundFunction(_)
        );
        if !matches!(replacer, Value::Undefined) && callable {
            let mut repl_args = vec![receiver];
            if let Some(r) = &replace_val {
                repl_args.push(r.clone());
            }
            return call_hook(replacer, Value::Object(*search_id), repl_args, ctx);
        }
    }
    replace_all_impl(&receiver, search_val, replace_val.as_ref(), ctx.heap)
}

pub fn replace_throwing(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let receiver = args.first().cloned().unwrap_or(Value::Undefined);
    let search_val = args.get(1);
    let replace_val = args.get(2).cloned();
    if let Some(Value::Object(search_id)) = search_val {
        let replacer = ctx.heap.get_prop(*search_id, "Symbol.replace");
        let callable = matches!(
            replacer,
            Value::Function(_)
                | Value::DynamicFunction(_)
                | Value::Builtin(_)
                | Value::BoundBuiltin(_, _, _)
                | Value::BoundFunction(_)
        );
        if !matches!(replacer, Value::Undefined) && callable {
            let mut repl_args = vec![receiver];
            if let Some(r) = &replace_val {
                repl_args.push(r.clone());
            }
            return call_hook(replacer, Value::Object(*search_id), repl_args, ctx);
        }
    }
    replace_impl(&receiver, search_val, replace_val.as_ref(), ctx.heap)
}

pub fn at(args: &[Value], _heap: &mut Heap) -> Value {
    let s = this_text(args);
    let index = args.get(1).map(to_number).unwrap_or(0.0).trunc();
    let index = if index.is_nan() { 0.0 } else { index };
    let index = if index < 0.0 { index + s.units() as f64 } else { index };
    if index < 0.0 { Value::Undefined } else { s.char_at(index as usize).map_or(Value::Undefined, Value::String) }
}

/// The position argument of `charAt` and the like; `None` lies outside every string.
fn position(args: &[Value]) -> Option<usize> {
    match args.get(1) {
        Some(Value::Int(index)) => usize::try_from(*index).ok(),
        None => Some(0),
        Some(value) => {
            let index = to_number(value).trunc();
            if index.is_nan() { Some(0) } else { (index >= 0.0).then_some(index as usize) }
        }
    }
}

pub fn char_at(args: &[Value], _heap: &mut Heap) -> Value {
    let Some(index) = position(args) else { return Value::String(JsStr::default()) };
    Value::String(match args.first() {
        Some(Value::String(text)) => text.char_at(index),
        _ => this_text(args).char_at(index),
    }
    .unwrap_or_default())
}

pub fn char_code_at(args: &[Value], _heap: &mut Heap) -> Value {
    let unit = position(args).and_then(|index| match args.first() {
        Some(Value::String(text)) => text.unit_at(index),
        _ => this_text(args).unit_at(index),
    });
    unit.map_or(Value::Number(f64::NAN), |unit| Value::Int(i32::from(unit)))
}

pub fn code_point_at(args: &[Value], _heap: &mut Heap) -> Value {
    let s = this_text(args);
    let Some(index) = position(args) else { return Value::Undefined };
    let Some(first) = s.unit_at(index) else { return Value::Undefined };
    let pair = s.unit_at(index + 1).and_then(|second| char::decode_utf16([first, second]).next()?.ok());
    Value::Int(pair.map_or(i32::from(first), |character| character as i32))
}

fn split_impl(receiver: &Value, sep_val: Option<&Value>, limit: usize, heap: &mut Heap) -> Value {
    let s = text_of(receiver);
    let parts: Vec<Value> = match sep_val {
        None | Some(Value::Undefined) => vec![Value::String(s)],
        Some(v) => {
            let sep = text_of(v);
            if sep.is_empty() {
                (0..s.units().min(limit)).filter_map(|index| s.char_at(index)).map(Value::String).collect()
            } else {
                s.split(sep.as_str()).take(limit).map(|part| Value::String(JsStr::from(part))).collect()
            }
        }
    };
    let new_id = heap.alloc_array();
    heap.array_splice(new_id, if limit == 0 { Vec::new() } else { parts });
    Value::Array(new_id)
}

pub fn split_throwing(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let receiver = args.first().cloned().unwrap_or(Value::Undefined);
    let sep_val = args.get(1);
    if let Some(Value::Object(sep_id)) = sep_val {
        let splitter = ctx.heap.get_prop(*sep_id, "Symbol.split");
        let callable = matches!(
            splitter,
            Value::Function(_)
                | Value::DynamicFunction(_)
                | Value::Builtin(_)
                | Value::BoundBuiltin(_, _, _)
                | Value::BoundFunction(_)
        );
        if !matches!(splitter, Value::Undefined) && callable {
            let limit = args.get(2).cloned().unwrap_or(Value::Undefined);
            return call_hook(splitter, Value::Object(*sep_id), vec![receiver, limit], ctx);
        }
    }
    // The limit is ToUint32 of the second argument; undefined means no limit.
    let limit = match args.get(2) {
        None | Some(Value::Undefined) => usize::MAX,
        Some(v) => {
            let n = to_number(v);
            if n.is_finite() {
                (n.trunc() as i64).rem_euclid(1 << 32) as usize
            } else {
                0
            }
        }
    };
    Ok(split_impl(&receiver, sep_val, limit, ctx.heap))
}

pub fn anchor(args: &[Value], _heap: &mut Heap) -> Value {
    let s = string_html_receiver(args);
    let name = args
        .get(1)
        .map(|v| html_escape(&to_prop_key(v)))
        .unwrap_or_default();
    Value::String(JsStr::from(format!(r#"<a name="{}">{}</a>"#, name, s)))
}

pub fn big(args: &[Value], _heap: &mut Heap) -> Value {
    let s = string_html_receiver(args);
    Value::String(JsStr::from(format!("<big>{}</big>", s)))
}

pub fn blink(args: &[Value], _heap: &mut Heap) -> Value {
    let s = string_html_receiver(args);
    Value::String(JsStr::from(format!("<blink>{}</blink>", s)))
}

pub fn bold(args: &[Value], _heap: &mut Heap) -> Value {
    let s = string_html_receiver(args);
    Value::String(JsStr::from(format!("<b>{}</b>", s)))
}

pub fn fixed(args: &[Value], _heap: &mut Heap) -> Value {
    let s = string_html_receiver(args);
    Value::String(JsStr::from(format!("<tt>{}</tt>", s)))
}

pub fn fontcolor(args: &[Value], _heap: &mut Heap) -> Value {
    let s = string_html_receiver(args);
    let color = args
        .get(1)
        .map(|v| html_escape(&to_prop_key(v)))
        .unwrap_or_default();
    Value::String(JsStr::from(format!(r#"<font color="{}">{}</font>"#, color, s)))
}

pub fn fontsize(args: &[Value], _heap: &mut Heap) -> Value {
    let s = string_html_receiver(args);
    let size = args
        .get(1)
        .map(|v| html_escape(&to_prop_key(v)))
        .unwrap_or_default();
    Value::String(JsStr::from(format!(r#"<font size="{}">{}</font>"#, size, s)))
}

pub fn italics(args: &[Value], _heap: &mut Heap) -> Value {
    let s = string_html_receiver(args);
    Value::String(JsStr::from(format!("<i>{}</i>", s)))
}

pub fn link(args: &[Value], _heap: &mut Heap) -> Value {
    let s = string_html_receiver(args);
    let url = args
        .get(1)
        .map(|v| html_escape(&to_prop_key(v)))
        .unwrap_or_default();
    Value::String(JsStr::from(format!(r#"<a href="{}">{}</a>"#, url, s)))
}

pub fn small(args: &[Value], _heap: &mut Heap) -> Value {
    let s = string_html_receiver(args);
    Value::String(JsStr::from(format!("<small>{}</small>", s)))
}

pub fn strike(args: &[Value], _heap: &mut Heap) -> Value {
    let s = string_html_receiver(args);
    Value::String(JsStr::from(format!("<strike>{}</strike>", s)))
}

pub fn sub(args: &[Value], _heap: &mut Heap) -> Value {
    let s = string_html_receiver(args);
    Value::String(JsStr::from(format!("<sub>{}</sub>", s)))
}

pub fn sup(args: &[Value], _heap: &mut Heap) -> Value {
    let s = string_html_receiver(args);
    Value::String(JsStr::from(format!("<sup>{}</sup>", s)))
}

pub fn substr(args: &[Value], _heap: &mut Heap) -> Value {
    let s = this_text(args);
    let start = args.get(1).map(to_number).unwrap_or(0.0);
    let len_val = args.get(2).map(to_number);
    let len_i = s.units() as i32;
    let start_i = if start.is_nan() || start.is_infinite() {
        0
    } else {
        start as i32
    };
    let from = if start_i >= 0 {
        start_i.min(len_i).max(0) as usize
    } else {
        (len_i + start_i).max(0) as usize
    };
    let count = len_val
        .map(|l| {
            if l.is_nan() || l.is_infinite() || l < 0.0 {
                len_i
            } else {
                l as i32
            }
        })
        .unwrap_or(len_i);
    let take_count = (count as usize).min(s.units().saturating_sub(from));
    Value::String(s.slice_units(from, from + take_count))
}

pub fn substring(args: &[Value], _heap: &mut Heap) -> Value {
    let text = this_text(args);
    let string_length = text.units() as i32;

    let start_number = args.get(1).map(to_number).unwrap_or(0.0);
    let end_number = args.get(2).map(to_number);

    let start_index = if start_number.is_nan() || start_number.is_infinite() {
        0
    } else {
        start_number as i32
    }
    .clamp(0, string_length);

    let end_index = end_number
        .map(|number| {
            if number.is_nan() || number.is_infinite() {
                0
            } else {
                number as i32
            }
            .clamp(0, string_length)
        })
        .unwrap_or(string_length);

    let (from_index, to_index) = if start_index <= end_index {
        (start_index, end_index)
    } else {
        (end_index, start_index)
    };

    Value::String(text.slice_units(from_index as usize, to_index as usize))
}

pub fn trim_left(args: &[Value], _heap: &mut Heap) -> Value {
    let s = this_text(args);
    Value::String(JsStr::from(s.trim_start_matches(super::regex_engine::is_space).to_string()))
}

pub fn trim_right(args: &[Value], _heap: &mut Heap) -> Value {
    let s = this_text(args);
    Value::String(JsStr::from(s.trim_end_matches(super::regex_engine::is_space).to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{Heap, Value};

    #[test]
    fn starts_with_basic() {
        let mut heap = Heap::new();
        assert_eq!(
            starts_with(
                &[
                    Value::String(JsStr::from("hello".to_string())),
                    Value::String(JsStr::from("he".to_string()))
                ],
                &mut heap
            ),
            Value::Bool(true)
        );
        assert_eq!(
            starts_with(
                &[
                    Value::String(JsStr::from("hello".to_string())),
                    Value::String(JsStr::from("lo".to_string()))
                ],
                &mut heap
            ),
            Value::Bool(false)
        );
    }

    #[test]
    fn ends_with_basic() {
        let mut heap = Heap::new();
        assert_eq!(
            ends_with(
                &[
                    Value::String(JsStr::from("hello".to_string())),
                    Value::String(JsStr::from("lo".to_string()))
                ],
                &mut heap
            ),
            Value::Bool(true)
        );
        assert_eq!(
            ends_with(
                &[
                    Value::String(JsStr::from("hello".to_string())),
                    Value::String(JsStr::from("he".to_string()))
                ],
                &mut heap
            ),
            Value::Bool(false)
        );
    }

    #[test]
    fn char_code_at_returns_code_at_index() {
        let mut heap = Heap::new();
        let args = [Value::String(JsStr::from("hello".to_string())), Value::Int(1)];
        let result = char_code_at(&args, &mut heap);
        assert_eq!(result, Value::Int(101), "'e' has code 101");
    }

    #[test]
    fn char_code_at_reads_a_long_string_unit_by_unit() {
        let mut heap = Heap::new();
        let text = Value::String(JsStr::from("a".repeat(200_000)));
        let mut total = 0.0;
        for i in 0..200_000 {
            if let Value::Int(code) = char_code_at(&[text.clone(), Value::Int(i)], &mut heap) {
                total += f64::from(code);
            }
        }
        assert_eq!(total, 97.0 * 200_000.0);
        let mixed = Value::String(JsStr::from("é😀a".to_string()));
        assert_eq!(char_code_at(&[mixed.clone(), Value::Int(1)], &mut heap), Value::Int(0xD83D));
        assert_eq!(char_code_at(&[mixed.clone(), Value::Int(2)], &mut heap), Value::Int(0xDE00));
        assert_eq!(char_code_at(&[mixed.clone(), Value::Int(3)], &mut heap), Value::Int(97));
        assert!(matches!(char_code_at(&[mixed, Value::Int(4)], &mut heap), Value::Number(n) if n.is_nan()));
    }

    #[test]
    fn split_honours_limit() {
        let mut heap = Heap::new();
        let text = Value::String(JsStr::from("a,b,c".to_string()));
        let sep = Value::String(JsStr::from(",".to_string()));
        let Value::Array(all) = split_impl(&text, Some(&sep), usize::MAX, &mut heap) else { panic!() };
        assert_eq!(heap.array_elements(all).unwrap().len(), 3);
        let Value::Array(two) = split_impl(&text, Some(&sep), 2, &mut heap) else { panic!() };
        assert_eq!(heap.array_elements(two).unwrap().len(), 2);
        let Value::Array(none) = split_impl(&text, Some(&sep), 0, &mut heap) else { panic!() };
        assert_eq!(heap.array_elements(none).unwrap().len(), 0);
    }

    #[test]
    fn char_code_at_negative_index_returns_nan() {
        let mut heap = Heap::new();
        let args = [Value::String(JsStr::from("abc".to_string())), Value::Int(-1)];
        let result = char_code_at(&args, &mut heap);
        assert!(matches!(result, Value::Number(n) if n.is_nan()));
    }

    #[test]
    fn char_code_at_out_of_range_returns_nan() {
        let mut heap = Heap::new();
        let args = [Value::String(JsStr::from("hi".to_string())), Value::Int(99)];
        let result = char_code_at(&args, &mut heap);
        assert!(matches!(result, Value::Number(n) if n.is_nan()));
    }

    #[test]
    fn code_point_at_basic_ascii() {
        let mut heap = Heap::new();
        let args = [Value::String(JsStr::from("hello".to_string())), Value::Int(1)];
        let result = code_point_at(&args, &mut heap);
        assert_eq!(result, Value::Int(101));
    }

    #[test]
    fn code_point_at_handles_surrogate_pairs() {
        let mut heap = Heap::new();
        let at_start = [Value::String(JsStr::from("😀".to_string())), Value::Int(0)];
        let at_second_unit = [Value::String(JsStr::from("😀".to_string())), Value::Int(1)];

        assert_eq!(code_point_at(&at_start, &mut heap), Value::Int(128512));
        assert_eq!(
            code_point_at(&at_second_unit, &mut heap),
            Value::Int(56832)
        );
    }
}

/// `String(value)` called as a function: objects convert through
/// `ToPrimitive` with the string hint, which may run script.
pub fn string_convert(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let value = args.first().cloned();
    match value {
        Some(value) if super::native_call::needs_to_primitive(&value, ctx.heap) => {
            let step = super::native_call::to_primitive_with(
                value,
                super::native_call::Hint::String,
                ctx.heap,
                Vec::new(),
                |_, primitive, heap| super::native_call::NativeStep::Done(string(&[primitive], heap)),
            );
            super::native_call::run(step, ctx.heap)
        }
        _ => Ok(string(args, ctx.heap)),
    }
}

/// The receiver as a string (`this` is `args[0]`).
fn this_text(args: &[Value]) -> JsStr {
    args.first().map(text_of).unwrap_or_default()
}

fn text_of(value: &Value) -> JsStr {
    match value {
        Value::String(text) => text.clone(),
        other => JsStr::from(other.to_string()),
    }
}

/// The text to look for: a missing argument searches for "undefined".
fn needle(args: &[Value]) -> JsStr {
    args.get(1).map(text_of).unwrap_or_else(|| "undefined".into())
}

/// A relative index (`slice`-style: negative counts from the end) clamped to `len`.
fn relative_index(value: Option<&Value>, len: usize, default: usize) -> usize {
    match value {
        None | Some(Value::Undefined) => default,
        Some(v) => {
            let n = super::to_number(v);
            let n = if n.is_nan() { 0.0 } else { n.trunc() };
            if n < 0.0 { (len as f64 + n).max(0.0) as usize } else { (n as usize).min(len) }
        }
    }
}

pub fn slice(args: &[Value], _heap: &mut Heap) -> Value {
    let text = this_text(args);
    let start = relative_index(args.get(1), text.units(), 0);
    let end = relative_index(args.get(2), text.units(), text.units());
    Value::String(text.slice_units(start, end))
}

fn search_position(args: &[Value], len: usize, default: usize) -> usize {
    match args.get(2) {
        None | Some(Value::Undefined) => default,
        Some(v) => {
            let n = super::to_number(v);
            if n.is_nan() { default } else { n.trunc().clamp(0.0, len as f64) as usize }
        }
    }
}

pub fn index_of(args: &[Value], _heap: &mut Heap) -> Value {
    let text = this_text(args);
    let from = search_position(args, text.units(), 0);
    Value::Int(text.find_units(&needle(args), from).map_or(-1, |index| index as i32))
}

pub fn last_index_of(args: &[Value], _heap: &mut Heap) -> Value {
    let text = this_text(args);
    let from = search_position(args, text.units(), text.units());
    Value::Int(text.rfind_units(&needle(args), from).map_or(-1, |index| index as i32))
}

pub fn concat(args: &[Value], _heap: &mut Heap) -> Value {
    let mut text = this_text(args);
    for part in args.iter().skip(1) {
        text = text.append(&text_of(part));
    }
    Value::String(text)
}

/// Compares by code points (no locale data): negative, zero or positive.
pub fn locale_compare(args: &[Value], _heap: &mut Heap) -> Value {
    let that = args.get(1).map(|v| v.to_string()).unwrap_or_else(|| "undefined".into());
    Value::Int(match this_text(args).as_str().cmp(that.as_str()) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    })
}

pub fn normalize(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    use unicode_normalization::UnicodeNormalization;
    let text = this_text(args);
    let form = match args.get(1) {
        None | Some(Value::Undefined) => "NFC".to_string(),
        Some(v) => v.to_string(),
    };
    let normalized: String = match form.as_str() {
        "NFC" => text.nfc().collect(),
        "NFD" => text.nfd().collect(),
        "NFKC" => text.nfkc().collect(),
        "NFKD" => text.nfkd().collect(),
        _ => {
            return Err(BuiltinError::Throw(super::error::range_error(
                &[Value::String("The normalization form should be one of NFC, NFD, NFKC, NFKD.".into())],
                ctx.heap,
            )));
        }
    };
    Ok(Value::String(JsStr::from(normalized)))
}

/// Strings here are always well-formed Unicode (no lone surrogates).
pub fn is_well_formed(_args: &[Value], _heap: &mut Heap) -> Value {
    Value::Bool(true)
}

pub fn to_well_formed(args: &[Value], _heap: &mut Heap) -> Value {
    Value::String(this_text(args))
}

/// `String.prototype.toString` / `valueOf`.
pub fn this_string_value(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    match args.first() {
        Some(Value::String(text)) => Ok(Value::String(text.clone())),
        Some(Value::Object(id)) if matches!(ctx.heap.wrapped_primitive(*id), Some(Value::String(_))) => {
            Ok(ctx.heap.wrapped_primitive(*id).unwrap_or(Value::Undefined))
        }
        _ => Err(BuiltinError::Throw(super::error::type_error(
            &[Value::String("String.prototype.valueOf requires that 'this' be a String".into())],
            ctx.heap,
        ))),
    }
}

/// `String.fromCodePoint(...codePoints)`.
pub fn from_code_point(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let mut text = String::new();
    for arg in args {
        let n = super::to_number(arg);
        match (n.fract() == 0.0 && (0.0..=1114111.0).contains(&n)).then(|| char::from_u32(n as u32)).flatten() {
            Some(c) => text.push(c),
            None if n.fract() == 0.0 && (0xD800 as f64..=0xDFFF as f64).contains(&n) => text.push('\u{FFFD}'),
            None => {
                return Err(BuiltinError::Throw(super::error::range_error(
                    &[Value::String(JsStr::from(format!("Invalid code point {}", arg)))],
                    ctx.heap,
                )));
            }
        }
    }
    Ok(Value::String(JsStr::from(text)))
}


/// `String.prototype[Symbol.iterator]()`: an iterator over the code points of `this`.
pub fn symbol_iterator(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let text = match args.first() {
        Some(Value::String(s)) => Value::String(s.clone()),
        Some(Value::Undefined | Value::Null) | None => {
            return Err(BuiltinError::Throw(super::error::type_error(
                &[Value::String(JsStr::from("String.prototype[Symbol.iterator] called on null or undefined".to_string()))],
                ctx.heap,
            )));
        }
        Some(other) => Value::String(JsStr::from(other.to_string())),
    };
    super::iterator::get_iterator(&[text], ctx)
}

/// `String.raw`, reading `template.raw` and its elements through the property protocol.
pub fn raw_throwing(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let template = match args.first() {
        // A tagged template's strings.
        Some(Value::Array(strings)) => {
            let raw = ctx.heap.get_array_prop(*strings, "raw");
            return Ok(compose_raw(&raw, args.get(1..).unwrap_or_default(), ctx.heap));
        }
        Some(Value::Object(template)) => *template,
        _ => return Ok(Value::String(JsStr::from(String::new()))),
    };
    let substitutions: Vec<Value> = args.iter().skip(1).cloned().collect();
    let step = super::array_generic::read_value(
        template,
        "raw",
        ctx.heap,
        Box::new(move |raw, heap| match raw {
            Value::Object(id) => super::array_generic::read_array_like(
                id,
                heap,
                Box::new(move |values, heap| super::native_call::NativeStep::Done(compose_raw(&values, &substitutions, heap))),
            ),
            Value::Array(_) => super::native_call::NativeStep::Done(compose_raw(&raw, &substitutions, heap)),
            _ => super::native_call::NativeStep::Done(Value::String(JsStr::from(String::new()))),
        }),
    );
    super::native_call::run(step, ctx.heap)
}

fn compose_raw(raw: &Value, substitutions: &[Value], heap: &Heap) -> Value {
    let parts: Vec<String> = match raw {
        Value::Array(id) => heap.array_elements(*id).map(|e| e.iter().map(|v| v.to_string()).collect()).unwrap_or_default(),
        _ => Vec::new(),
    };
    let mut text = String::new();
    for (i, part) in parts.iter().enumerate() {
        text.push_str(part);
        if i + 1 < parts.len() && let Some(sub) = substitutions.get(i) {
            text.push_str(&sub.to_string());
        }
    }
    Value::String(JsStr::from(text))
}
