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

fn string_html_receiver(args: &[Value]) -> String {
    args.first().map(to_prop_key).unwrap_or_default()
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
        Some(Value::BigInt(digits)) => digits.clone(),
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
    let s = string_html_receiver(args);
    let search = args.get(1).map(|v| v.to_string()).unwrap_or_default();
    let pos = args
        .get(2)
        .map(|v| super::to_number(v) as usize)
        .unwrap_or(0);
    Value::Bool(s.get(pos..).unwrap_or("").contains(search.as_str()))
}

pub fn trim(args: &[Value], _heap: &mut Heap) -> Value {
    let s = match args.first() {
        Some(Value::String(x)) => x.to_string(),
        Some(v) => v.to_string().into(),
        None => String::new(),
    };
    Value::String(JsStr::from(s.trim_matches(super::regex_engine::is_space).to_string()))
}

pub fn to_lower_case(args: &[Value], _heap: &mut Heap) -> Value {
    let s = match args.first() {
        Some(Value::String(x)) => x.to_string(),
        Some(v) => v.to_string().into(),
        None => String::new(),
    };
    Value::String(JsStr::from(s.to_lowercase()))
}

pub fn to_upper_case(args: &[Value], _heap: &mut Heap) -> Value {
    let s = match args.first() {
        Some(Value::String(x)) => x.to_string(),
        Some(v) => v.to_string().into(),
        None => String::new(),
    };
    Value::String(JsStr::from(s.to_uppercase()))
}

pub fn starts_with(args: &[Value], _heap: &mut Heap) -> Value {
    let s = string_html_receiver(args);
    let search = args.get(1).map(|v| v.to_string()).unwrap_or_default();
    let pos = args.get(2).map(super::to_number).unwrap_or(0.0);
    let pos = if pos.is_nan() || pos < 0.0 {
        0
    } else {
        pos.min(s.len() as f64) as usize
    };
    Value::Bool(s.get(pos..).unwrap_or("").starts_with(&search))
}

pub fn ends_with(args: &[Value], _heap: &mut Heap) -> Value {
    let s = string_html_receiver(args);
    let search = args.get(1).map(|v| v.to_string()).unwrap_or_default();
    let len = s.len() as f64;
    let end = args.get(2).map(super::to_number).unwrap_or(len);
    let end = if end.is_nan() || end < 0.0 {
        len
    } else {
        end.min(len)
    };
    let end_pos = (end as usize).min(s.len());
    Value::Bool(s.get(..end_pos).unwrap_or("").ends_with(&search))
}

pub fn pad_start(args: &[Value], _heap: &mut Heap) -> Value {
    let s = string_html_receiver(args);
    let target_len = args
        .get(1)
        .map(|v| super::to_number(v) as usize)
        .unwrap_or(0);
    let pad_str = args
        .get(2)
        .map(|v| v.to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| " ".to_string());
    if s.len() >= target_len {
        return Value::String(JsStr::from(s));
    }
    let needed = target_len - s.len();
    let pad_repeated: String = pad_str.chars().cycle().take(needed).collect();
    Value::String(JsStr::from(format!("{}{}", pad_repeated, s)))
}

pub fn pad_end(args: &[Value], _heap: &mut Heap) -> Value {
    let s = string_html_receiver(args);
    let target_len = args
        .get(1)
        .map(|v| super::to_number(v) as usize)
        .unwrap_or(0);
    let pad_str = args
        .get(2)
        .map(|v| v.to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| " ".to_string());
    if s.len() >= target_len {
        return Value::String(JsStr::from(s));
    }
    let needed = target_len - s.len();
    let pad_repeated: String = pad_str.chars().cycle().take(needed).collect();
    Value::String(JsStr::from(format!("{}{}", s, pad_repeated)))
}

pub fn repeat(args: &[Value], _heap: &mut Heap) -> Value {
    let s = match args.first() {
        Some(Value::String(x)) => x.to_string(),
        Some(v) => v.to_string().into(),
        None => String::new(),
    };
    let count = match args.get(1) {
        Some(v) => super::to_number(v),
        None => 0.0,
    };
    let n = if count.is_nan() || count < 0.0 || count.is_infinite() {
        0
    } else {
        count as i32
    };
    let n = n.max(0) as usize;
    Value::String(JsStr::from(s.repeat(n)))
}

pub fn from_char_code(args: &[Value], _heap: &mut Heap) -> Value {
    let mut s = String::new();
    for v in args {
        let n = super::to_number(v);
        let code = if n.is_nan() || n.is_infinite() {
            0
        } else {
            n as i32
        };
        if let Some(c) = char::from_u32(code as u32 & 0xFFFF) {
            s.push(c);
        }
    }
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
    let s = match args.first() {
        Some(Value::String(x)) => x.to_string(),
        Some(v) => v.to_string().into(),
        None => return Value::Undefined,
    };
    let idx = args.get(1).map(to_number).unwrap_or(f64::NAN);
    let i = if idx.is_nan() || idx.is_infinite() {
        0
    } else {
        idx as i32
    };
    let chars: Vec<u16> = s.encode_utf16().collect();
    let len = chars.len() as i32;
    let pos = if i < 0 { len + i } else { i };
    if pos < 0 || pos >= len {
        return Value::Undefined;
    }
    let ch = chars.get(pos as usize).map(|u| String::from_utf16_lossy(&[*u])).unwrap_or_default();
    Value::String(JsStr::from(ch))
}

thread_local! {
    /// The string `charAt` and `charCodeAt` last read, and whether it is ASCII. Holding the
    /// string keeps its allocation alive, so a pointer match means the same text. A loop that reads
    /// a long string one unit at a time then costs O(1) per read instead of a copy of the string.
    static LAST_READ: std::cell::RefCell<Option<(JsStr, bool)>> = const { std::cell::RefCell::new(None) };
}

fn is_ascii_cached(s: &JsStr) -> bool {
    LAST_READ.with(|cell| {
        let mut last = cell.borrow_mut();
        if let Some((text, ascii)) = last.as_ref()
            && JsStr::ptr_eq(text, s)
        {
            return *ascii;
        }
        let ascii = s.as_str().is_ascii();
        *last = Some((s.clone(), ascii));
        ascii
    })
}

/// The UTF-16 unit at `index` of a string, without copying the string.
fn unit_at(s: &JsStr, index: usize) -> Option<u16> {
    if is_ascii_cached(s) {
        return s.as_str().as_bytes().get(index).map(|b| u16::from(*b));
    }
    s.as_str().encode_utf16().nth(index)
}

pub fn char_at(args: &[Value], _heap: &mut Heap) -> Value {
    let idx = args.get(1).map(to_number).unwrap_or(0.0);
    let i = if idx.is_nan() || idx.is_infinite() {
        0
    } else {
        idx as i32
    };
    if let Some(Value::String(x)) = args.first() {
        if i < 0 {
            return Value::String(JsStr::from(String::new()));
        }
        return match unit_at(x, i as usize) {
            Some(unit) => Value::String(JsStr::from(String::from_utf16_lossy(&[unit]))),
            None => Value::String(JsStr::from(String::new())),
        };
    }
    let s = match args.first() {
        Some(v) => v.to_string(),
        None => String::new(),
    };
    let chars: Vec<u16> = s.encode_utf16().collect();
    let len = chars.len() as i32;
    let pos = if i < 0 { (len + i).max(0) } else { i.min(len) };
    let ch = chars.get(pos as usize).map(|u| String::from_utf16_lossy(&[*u])).unwrap_or_default();
    Value::String(JsStr::from(ch))
}

pub fn char_code_at(args: &[Value], _heap: &mut Heap) -> Value {
    let idx = args.get(1).map(to_number).unwrap_or(0.0);
    let i = if idx.is_nan() || idx.is_infinite() {
        0
    } else {
        idx as i32
    };
    if i < 0 {
        return Value::Number(f64::NAN);
    }
    if let Some(Value::String(x)) = args.first() {
        return Value::Number(unit_at(x, i as usize).map_or(f64::NAN, f64::from));
    }
    let s = match args.first() {
        Some(v) => v.to_string(),
        None => return Value::Number(f64::NAN),
    };
    let chars: Vec<u16> = s.encode_utf16().collect();
    let code = chars.get(i as usize).map_or(f64::NAN, |u| *u as f64);
    Value::Number(code)
}

pub fn code_point_at(args: &[Value], _heap: &mut Heap) -> Value {
    let s = match args.first() {
        Some(Value::String(x)) => x.to_string(),
        Some(v) => v.to_string().into(),
        None => return Value::Undefined,
    };
    let idx = args.get(1).map(to_number).unwrap_or(0.0);
    let i = if idx.is_nan() {
        0i64
    } else if idx.is_infinite() {
        return Value::Undefined;
    } else {
        idx.trunc() as i64
    };
    if i < 0 {
        return Value::Undefined;
    }
    let units: Vec<u16> = s.encode_utf16().collect();
    let pos = i as usize;
    if pos >= units.len() {
        return Value::Undefined;
    }
    let first = units[pos];
    let code_point = if (0xD800..=0xDBFF).contains(&first) && pos + 1 < units.len() {
        let second = units[pos + 1];
        if (0xDC00..=0xDFFF).contains(&second) {
            0x10000 + (((first as u32 - 0xD800) << 10) | (second as u32 - 0xDC00))
        } else {
            first as u32
        }
    } else {
        first as u32
    };
    Value::Number(code_point as f64)
}

fn split_impl(receiver: &Value, sep_val: Option<&Value>, limit: usize, heap: &mut Heap) -> Value {
    let s = match receiver {
        Value::String(x) => x.to_string(),
        _ => receiver.to_string().into(),
    };
    let parts: Vec<Value> = match sep_val {
        None | Some(Value::Undefined) => vec![Value::String(JsStr::from(s.clone()))],
        Some(v) => {
            let sep = v.to_string();
            if sep.is_empty() {
                s.chars().map(|c| Value::String(JsStr::from(c.to_string()))).collect()
            } else {
                s.split(&sep)
                    .map(|p| Value::String(JsStr::from(p.to_string())))
                    .collect()
            }
        }
    };
    let new_id = heap.alloc_array();
    for p in parts.into_iter().take(limit) {
        heap.array_push(new_id, p);
    }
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
    let s = match args.first() {
        Some(Value::String(x)) => x.to_string(),
        Some(v) => v.to_string().into(),
        None => String::new(),
    };
    let start = args.get(1).map(to_number).unwrap_or(0.0);
    let len_val = args.get(2).map(to_number);
    let chars: Vec<u16> = s.encode_utf16().collect();
    let len_i = chars.len() as i32;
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
    let take_count = (count as usize).min(chars.len().saturating_sub(from));
    let result = String::from_utf16_lossy(&chars[from..from + take_count]);
    Value::String(JsStr::from(result))
}

pub fn substring(args: &[Value], _heap: &mut Heap) -> Value {
    let string_value = match args.first() {
        Some(Value::String(value)) => value.to_string(),
        Some(value) => value.to_string().into(),
        None => String::new(),
    };
    let chars: Vec<u16> = string_value.encode_utf16().collect();
    let string_length = chars.len() as i32;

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

    let result = String::from_utf16_lossy(&chars[from_index as usize..to_index as usize]);
    Value::String(JsStr::from(result))
}

pub fn trim_left(args: &[Value], _heap: &mut Heap) -> Value {
    let s = match args.first() {
        Some(Value::String(x)) => x.to_string(),
        Some(v) => v.to_string().into(),
        None => String::new(),
    };
    Value::String(JsStr::from(s.trim_start_matches(super::regex_engine::is_space).to_string()))
}

pub fn trim_right(args: &[Value], _heap: &mut Heap) -> Value {
    let s = match args.first() {
        Some(Value::String(x)) => x.to_string(),
        Some(v) => v.to_string().into(),
        None => String::new(),
    };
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
        assert_eq!(result, Value::Number(101.0), "'e' has code 101");
    }

    #[test]
    fn char_code_at_reads_a_long_string_unit_by_unit() {
        let mut heap = Heap::new();
        let text = Value::String(JsStr::from("a".repeat(200_000)));
        let mut total = 0.0;
        for i in 0..200_000 {
            if let Value::Number(code) = char_code_at(&[text.clone(), Value::Int(i)], &mut heap) {
                total += code;
            }
        }
        assert_eq!(total, 97.0 * 200_000.0);
        let mixed = Value::String(JsStr::from("é😀a".to_string()));
        assert_eq!(char_code_at(&[mixed.clone(), Value::Int(1)], &mut heap), Value::Number(f64::from(0xD83Du16)));
        assert_eq!(char_code_at(&[mixed.clone(), Value::Int(2)], &mut heap), Value::Number(f64::from(0xDE00u16)));
        assert_eq!(char_code_at(&[mixed.clone(), Value::Int(3)], &mut heap), Value::Number(97.0));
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
        assert_eq!(result, Value::Number(101.0));
    }

    #[test]
    fn code_point_at_handles_surrogate_pairs() {
        let mut heap = Heap::new();
        let at_start = [Value::String(JsStr::from("😀".to_string())), Value::Int(0)];
        let at_second_unit = [Value::String(JsStr::from("😀".to_string())), Value::Int(1)];

        assert_eq!(code_point_at(&at_start, &mut heap), Value::Number(128512.0));
        assert_eq!(
            code_point_at(&at_second_unit, &mut heap),
            Value::Number(56832.0)
        );
    }
}

/// `String(value)` called as a function: objects convert through
/// `ToPrimitive` with the string hint, which may run script.
pub fn string_convert(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let value = args.first().cloned();
    match value {
        Some(value) if super::native_call::needs_to_primitive(&value, ctx.heap) => {
            let step = super::native_call::to_primitive(
                value,
                super::native_call::Hint::String,
                ctx.heap,
                Box::new(|primitive, heap| super::native_call::NativeStep::Done(string(&[primitive], heap))),
            );
            super::native_call::run(step, ctx.heap)
        }
        _ => Ok(string(args, ctx.heap)),
    }
}

/// The receiver as a string (`this` is `args[0]`).
fn this_text(args: &[Value]) -> String {
    match args.first() {
        Some(Value::String(text)) => text.to_string().into(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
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
    let chars: Vec<u16> = this_text(args).encode_utf16().collect();
    let start = relative_index(args.get(1), chars.len(), 0);
    let end = relative_index(args.get(2), chars.len(), chars.len());
    Value::String(if start < end { String::from_utf16_lossy(&chars[start..end]).into() } else { String::new().into() })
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
    let chars: Vec<u16> = this_text(args).encode_utf16().collect();
    let needle: Vec<u16> = args.get(1).map(|v| v.to_string()).unwrap_or_else(|| "undefined".into()).encode_utf16().collect();
    let from = match args.get(2) {
        None | Some(Value::Undefined) => 0,
        Some(v) => {
            let n = super::to_number(v);
            if n.is_nan() { 0 } else { n.trunc().clamp(0.0, chars.len() as f64) as usize }
        }
    };
    let found = (from..=chars.len().saturating_sub(needle.len()))
        .find(|&i| i + needle.len() <= chars.len() && chars[i..i + needle.len()] == needle[..]);
    Value::Int(found.map(|i| i as i32).unwrap_or(-1))
}

pub fn last_index_of(args: &[Value], _heap: &mut Heap) -> Value {
    let chars: Vec<u16> = this_text(args).encode_utf16().collect();
    let needle: Vec<u16> = args.get(1).map(|v| v.to_string()).unwrap_or_else(|| "undefined".into()).encode_utf16().collect();
    if needle.len() > chars.len() {
        return Value::Int(-1);
    }
    let from = search_position(args, chars.len(), chars.len()).min(chars.len() - needle.len());
    let found = (0..=from).rev().find(|&i| chars[i..i + needle.len()] == needle[..]);
    Value::Int(found.map(|i| i as i32).unwrap_or(-1))
}

pub fn concat(args: &[Value], _heap: &mut Heap) -> Value {
    let mut text = this_text(args);
    for part in args.iter().skip(1) {
        text.push_str(&part.to_string());
    }
    Value::String(JsStr::from(text))
}

/// Compares by code points (no locale data): negative, zero or positive.
pub fn locale_compare(args: &[Value], _heap: &mut Heap) -> Value {
    let that = args.get(1).map(|v| v.to_string()).unwrap_or_else(|| "undefined".into());
    Value::Int(match this_text(args).cmp(&that) {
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
    Value::String(JsStr::from(this_text(args)))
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
