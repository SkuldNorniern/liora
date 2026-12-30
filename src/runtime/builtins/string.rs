use crate::runtime::JsStr;
use crate::runtime::js_str::TextBuilder;
use super::{BuiltinContext, BuiltinError, to_number, to_text};
use crate::runtime::{Heap, Value};

fn html_escape(s: &str) -> String {
    s.replace('"', "&quot;")
}

fn string_html_receiver(args: &[Value]) -> JsStr {
    match args.first() {
        Some(Value::String(text)) => text.clone(),
        other => other.map(to_text).unwrap_or_default().into(),
    }
}

/// `__liora_template(place)`: the strings of the tagged template at `place`, once it has run;
/// `__liora_template(place, strings, raw)` makes them.
pub fn template_strings(args: &[Value], heap: &mut Heap) -> Value {
    let Some(Value::Int(place)) = args.first() else { return Value::Undefined };
    let place = *place as i64;
    if let (Some(Value::Array(strings)), Some(raw)) = (args.get(1), args.get(2)) {
        if let Value::Array(raw) = raw {
            heap.array_seal(*raw, true);
        }
        heap.define_array_named(*strings, "raw", raw.clone(), 0);
        heap.array_seal(*strings, true);
        heap.template_strings.insert(place, Value::Array(*strings));
    }
    heap.template_strings.get(&place).cloned().unwrap_or(Value::Undefined)
}

pub fn string(args: &[Value], heap: &mut Heap) -> Value {
    let arg = match args.first() {
        Some(Value::BigInt(digits)) => digits.to_string(),
        Some(Value::String(text)) => return Value::String(text.clone()),
        Some(Value::Symbol(id)) => match heap.symbol_description(*id) {
            Some(description) => return Value::String(JsStr::from("Symbol(").append(&JsStr::from_carrier(description)).append_str(")")),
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
    Value::String(s.trim_by(true, true, crate::runtime::regex::is_space))
}

pub fn to_lower_case(args: &[Value], _heap: &mut Heap) -> Value {
    let s = this_text(args);
    Value::String(s.map_text(|part| part.to_lowercase()))
}

pub fn to_upper_case(args: &[Value], _heap: &mut Heap) -> Value {
    let s = this_text(args);
    Value::String(s.map_text(|part| part.to_uppercase()))
}

pub fn starts_with(args: &[Value], _heap: &mut Heap) -> Value {
    let s = this_text(args);
    let from = search_position(args, s.units(), 0);
    let needle = needle(args);
    Value::Bool(s.matches_at(&needle, from))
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
    let mut text = TextBuilder::default();
    units.for_each(|unit| text.push_unit(unit));
    Value::String(text.finish_js())
}

/// Calls a pattern's `Symbol.replace`, `Symbol.match`, ... method: the native ones at once,
/// anything else through the VM.
pub(super) fn call_hook(callee: Value, this_arg: Value, args: Vec<Value>, ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    if let Value::Builtin(id) = callee {
        let mut all = Vec::with_capacity(args.len() + 1);
        all.push(this_arg);
        all.extend(args);
        return super::dispatch(id | ctx.heap.realm_tag(), &all, ctx);
    }
    Err(BuiltinError::Invoke { callee, this_arg, args, new_object: None })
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
    let Some((point, _)) = s.code_point_at(index) else { return Value::Undefined };
    Value::Int(point as i32)
}

pub(super) fn split_impl(receiver: &Value, sep_val: Option<&Value>, limit: usize, heap: &mut Heap) -> Value {
    let s = text_of(receiver);
    let parts: Vec<Value> = match sep_val {
        None | Some(Value::Undefined) => vec![Value::String(s)],
        Some(v) => {
            let sep = text_of(v);
            if sep.is_empty() {
                (0..s.units().min(limit)).filter_map(|index| s.char_at(index)).map(Value::String).collect()
            } else if s.has_lone() || sep.has_lone() {
                s.split_units(&sep).into_iter().take(limit).map(Value::String).collect()
            } else {
                s.split(sep.as_str()).take(limit).map(|part| Value::String(JsStr::from(part))).collect()
            }
        }
    };
    let new_id = heap.alloc_array();
    heap.array_splice(new_id, if limit == 0 { Vec::new() } else { parts });
    Value::Array(new_id)
}

pub fn anchor(args: &[Value], _heap: &mut Heap) -> Value {
    let s = string_html_receiver(args);
    let name = args
        .get(1)
        .map(|v| html_escape(&to_text(v)))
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
        .map(|v| html_escape(&to_text(v)))
        .unwrap_or_default();
    Value::String(JsStr::from(format!(r#"<font color="{}">{}</font>"#, color, s)))
}

pub fn fontsize(args: &[Value], _heap: &mut Heap) -> Value {
    let s = string_html_receiver(args);
    let size = args
        .get(1)
        .map(|v| html_escape(&to_text(v)))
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
        .map(|v| html_escape(&to_text(v)))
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
    let size = s.units() as f64;
    let start = integer_of(args.get(1));
    let from = if start < 0.0 { (size + start).max(0.0) } else { start.min(size) };
    let length = match args.get(2) {
        None | Some(Value::Undefined) => size,
        Some(value) => integer_of(Some(value)),
    };
    let to = (from + length.clamp(0.0, size)).min(size);
    if from >= to {
        return Value::String(JsStr::default());
    }
    Value::String(s.slice_units(from as usize, to as usize))
}

/// `ToIntegerOrInfinity` of an argument that is already a primitive.
fn integer_of(value: Option<&Value>) -> f64 {
    let n = value.map_or(0.0, to_number);
    if n.is_nan() { 0.0 } else { n.trunc() }
}

pub fn substring(args: &[Value], _heap: &mut Heap) -> Value {
    let text = this_text(args);
    let size = text.units() as f64;
    let start = integer_of(args.get(1)).clamp(0.0, size);
    let end = match args.get(2) {
        None | Some(Value::Undefined) => size,
        Some(value) => integer_of(Some(value)).clamp(0.0, size),
    };
    let (from, to) = if start <= end { (start, end) } else { (end, start) };
    Value::String(text.slice_units(from as usize, to as usize))
}

pub fn trim_left(args: &[Value], _heap: &mut Heap) -> Value {
    let s = this_text(args);
    Value::String(s.trim_by(true, false, crate::runtime::regex::is_space))
}

pub fn trim_right(args: &[Value], _heap: &mut Heap) -> Value {
    let s = this_text(args);
    Value::String(s.trim_by(false, true, crate::runtime::regex::is_space))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{Heap, Value};

    #[test]
    fn symbol_wrappers_convert_by_their_to_primitive_and_raw_needs_a_template() {
        let result = crate::driver::Driver::run_to_string(
            "function main() {
                const tried = run => { try { run(); return 'fine'; } catch (e) { return e.name; } };
                const wrapper = Object(Symbol('s')), first = [tried(() => Number(wrapper)), tried(() => String(wrapper)), tried(() => String.raw())];
                delete Symbol.prototype[Symbol.toPrimitive];
                Symbol.prototype.valueOf = () => 7;
                return first.join() + ',' + Number(wrapper);
            }",
        );
        assert_eq!(result.unwrap(), "TypeError,TypeError,TypeError,7");
    }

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
/// `ToPrimitive` with the string hint, which may run script. Under `new`, the object `new` made
/// wraps the text.
pub fn string_convert(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let value = args.first().cloned();
    if let Some(Value::Object(id)) = &value
        && matches!(ctx.heap.wrapped_primitive(*id), Some(Value::Symbol(_)))
        && matches!(ctx.heap.get_prop(*id, "Symbol.toPrimitive"), Value::Builtin(_))
    {
        let message = Value::String(JsStr::from("Cannot convert a Symbol value to a string".to_string()));
        return Err(BuiltinError::Throw(super::error::type_error(&[message], ctx.heap)));
    }
    let wrapper = if ctx.heap.constructing_builtin { ctx.heap.constructing_receiver } else { None };
    match value {
        Some(value) if super::native_call::needs_to_primitive(&value, ctx.heap) => {
            let state = wrapper.map(Value::Object).into_iter().collect();
            let step = super::native_call::to_primitive_with(value, super::native_call::Hint::String, ctx.heap, state, |state, primitive, heap| {
                if matches!(primitive, Value::Symbol(_)) && !state.is_empty() {
                    let message = Value::String(JsStr::from("Cannot convert a Symbol value to a string".to_string()));
                    return super::native_call::NativeStep::Throw(super::error::type_error(&[message], heap));
                }
                let text = string(&[primitive], heap);
                match state.first() {
                    Some(Value::Object(id)) => {
                        heap.install_wrapped_primitive(*id, text);
                        super::native_call::NativeStep::Done(Value::Object(*id))
                    }
                    _ => super::native_call::NativeStep::Done(text),
                }
            });
            super::native_call::run(step, ctx.heap)
        }
        Some(Value::Symbol(_)) if wrapper.is_some() => {
            let message = Value::String(JsStr::from("Cannot convert a Symbol value to a string".to_string()));
            Err(BuiltinError::Throw(super::error::type_error(&[message], ctx.heap)))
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
    use unicode_normalization::UnicodeNormalization;
    let that = args.get(1).map(text_of).unwrap_or_else(|| "undefined".into());
    let compose = |text: JsStr| text.map_text(|part| part.nfc().collect());
    Value::Int(match compose(this_text(args)).cmp(&compose(that)) {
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
    let normalized = match form.as_str() {
        "NFC" => text.map_text(|part| part.nfc().collect()),
        "NFD" => text.map_text(|part| part.nfd().collect()),
        "NFKC" => text.map_text(|part| part.nfkc().collect()),
        "NFKD" => text.map_text(|part| part.nfkd().collect()),
        _ => {
            return Err(BuiltinError::Throw(super::error::range_error(
                &[Value::String("The normalization form should be one of NFC, NFD, NFKC, NFKD.".into())],
                ctx.heap,
            )));
        }
    };
    Ok(Value::String(normalized))
}

pub fn is_well_formed(args: &[Value], _heap: &mut Heap) -> Value {
    Value::Bool(!this_text(args).has_lone())
}

pub fn to_well_formed(args: &[Value], _heap: &mut Heap) -> Value {
    Value::String(this_text(args).to_well_formed())
}

/// `String.prototype.toString` / `valueOf`.
pub fn this_string_value(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    match args.first() {
        Some(Value::String(text)) => Ok(Value::String(text.clone())),
        Some(Value::Object(id)) if matches!(ctx.heap.wrapped_primitive(*id), Some(Value::String(_))) => {
            Ok(ctx.heap.wrapped_primitive(*id).unwrap_or(Value::Undefined))
        }
        Some(Value::Object(id)) if ctx.heap.string_prototype() == Some(*id) => Ok(Value::String(JsStr::default())),
        _ => Err(BuiltinError::Throw(super::error::type_error(
            &[Value::String("String.prototype.valueOf requires that 'this' be a String".into())],
            ctx.heap,
        ))),
    }
}

/// `String.fromCodePoint(...codePoints)`.
pub fn from_code_point(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let mut text = TextBuilder::default();
    for arg in args {
        let n = super::to_number(arg);
        match (n.fract() == 0.0 && (0.0..=1114111.0).contains(&n)).then(|| char::from_u32(n as u32)).flatten() {
            Some(c) => text.push(c.encode_utf8(&mut [0; 4])),
            None if n.fract() == 0.0 && (0xD800 as f64..=0xDFFF as f64).contains(&n) => text.push_unit(n as u16),
            None => {
                return Err(BuiltinError::Throw(super::error::range_error(
                    &[Value::String(JsStr::from(format!("Invalid code point {}", arg)))],
                    ctx.heap,
                )));
            }
        }
    }
    Ok(Value::String(text.finish_js()))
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
        Some(other) => Value::String(other.text()),
    };
    super::iterator::get_iterator(&[text], ctx)
}

/// `String.raw` of the strings of a tagged template; any other template runs `generic.js`.
pub fn raw_throwing(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let Some(Value::Array(strings)) = args.first() else {
        let message = Value::String(JsStr::from("Cannot convert undefined or null to object".to_string()));
        return Err(BuiltinError::Throw(super::error::type_error(&[message], ctx.heap)));
    };
    let raw = ctx.heap.get_array_prop(*strings, "raw");
    Ok(compose_raw(&raw, args.get(1..).unwrap_or_default(), ctx.heap))
}

fn compose_raw(raw: &Value, substitutions: &[Value], heap: &Heap) -> Value {
    let parts: Vec<JsStr> = match raw {
        Value::Array(id) => heap.array_elements(*id).map(|e| e.iter().map(Value::text).collect()).unwrap_or_default(),
        _ => Vec::new(),
    };
    let mut text = TextBuilder::default();
    for (i, part) in parts.iter().enumerate() {
        text.push_js(part);
        if i + 1 < parts.len() && let Some(sub) = substitutions.get(i) {
            text.push_js(&sub.text());
        }
    }
    Value::String(text.finish_js())
}
