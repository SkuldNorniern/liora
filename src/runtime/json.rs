use crate::runtime::js_str::{DEEPEST, JsStr, TextBuilder, refuse_depth};
use super::heap::property_map::PropertyMap;
use super::{Heap, Value};
use crate::fast_hash::HashSet;

#[derive(Debug)]
pub struct JsonParseError {
    pub message: String,
    pub offset: usize,
}

fn skip_ws(s: &JsStr, i: &mut usize) {
    let bytes = s.as_bytes();
    while *i < bytes.len() {
        let b = bytes[*i];
        if b == b' ' || b == b'\t' || b == b'\n' || b == b'\r' {
            *i += 1;
        } else {
            break;
        }
    }
}

#[inline(always)]
fn hex_nibble(byte: u8) -> Option<u16> {
    match byte {
        b'0'..=b'9' => Some((byte - b'0') as u16),
        b'a'..=b'f' => Some((byte - b'a' + 10) as u16),
        b'A'..=b'F' => Some((byte - b'A' + 10) as u16),
        _ => None,
    }
}

#[inline(always)]
fn parse_u16_escape(bytes: &[u8], offset: usize) -> Option<u16> {
    if offset + 4 > bytes.len() {
        return None;
    }
    let b0 = hex_nibble(bytes[offset])?;
    let b1 = hex_nibble(bytes[offset + 1])?;
    let b2 = hex_nibble(bytes[offset + 2])?;
    let b3 = hex_nibble(bytes[offset + 3])?;
    Some((b0 << 12) | (b1 << 8) | (b2 << 4) | b3)
}

/// The string at `i` when it is written as it is, without escapes.
#[inline]
fn plain_string<'a>(s: &'a JsStr, i: &mut usize) -> Option<&'a str> {
    let bytes = s.as_bytes();
    if bytes.get(*i) != Some(&b'"') || s.has_lone() {
        return None;
    }
    let start = *i + 1;
    let length = bytes[start..].iter().position(|&b| b == b'"' || b == b'\\' || b < 0x20)?;
    if bytes[start + length] != b'"' {
        return None;
    }
    *i = start + length + 1;
    Some(&s.as_str()[start..start + length])
}

fn parse_string(s: &JsStr, i: &mut usize) -> Result<JsStr, JsonParseError> {
    let bytes = s.as_bytes();
    if *i >= bytes.len() || bytes[*i] != b'"' {
        return Err(JsonParseError {
            message: "expected string".to_string(),
            offset: *i,
        });
    }
    *i += 1;
    let mut out = TextBuilder::default();
    while *i < bytes.len() {
        let run = bytes[*i..].iter().position(|&b| b == b'"' || b == b'\\' || b < 0x20).unwrap_or(bytes.len() - *i);
        if run > 0 {
            out.push_range(s, *i, *i + run);
            *i += run;
            continue;
        }
        let b = bytes[*i];
        if b == b'"' {
            *i += 1;
            return Ok(out.finish_js());
        }
        if b == b'\\' {
            *i += 1;
            if *i >= bytes.len() {
                return Err(JsonParseError {
                    message: "unexpected end after backslash".to_string(),
                    offset: *i,
                });
            }
            let c = bytes[*i];
            *i += 1;
            match c {
                b'"' => out.push("\""),
                b'\\' => out.push("\\"),
                b'/' => out.push("/"),
                b'b' => out.push("\u{0008}"),
                b'f' => out.push("\u{000C}"),
                b'n' => out.push("\n"),
                b'r' => out.push("\r"),
                b't' => out.push("\t"),
                b'u' => {
                    if *i + 4 > bytes.len() {
                        return Err(JsonParseError {
                            message: "incomplete unicode escape".to_string(),
                            offset: *i,
                        });
                    }
                    let code_unit = parse_u16_escape(bytes, *i).ok_or_else(|| JsonParseError {
                        message: "invalid unicode escape".to_string(),
                        offset: *i,
                    })?;
                    *i += 4;
                    out.push_unit(code_unit);
                }
                _ => {
                    return Err(JsonParseError {
                        message: "invalid escape sequence".to_string(),
                        offset: *i - 1,
                    });
                }
            }
        } else {
            return Err(JsonParseError {
                message: "unescaped control character".to_string(),
                offset: *i,
            });
        }
    }
    Err(JsonParseError {
        message: "unclosed string".to_string(),
        offset: *i,
    })
}

fn parse_number(s: &JsStr, i: &mut usize) -> Result<Value, JsonParseError> {
    let start = *i;
    let bytes = s.as_bytes();
    let digits = bytes[start..].iter().take(10).take_while(|byte| byte.is_ascii_digit()).count();
    if (1..10).contains(&digits) && (digits == 1 || bytes[start] != b'0') && !matches!(bytes.get(start + digits), Some(b'.' | b'e' | b'E')) {
        *i += digits;
        return Ok(Value::Int(bytes[start..*i].iter().fold(0, |number, digit| number * 10 + i32::from(digit - b'0'))));
    }
    if *i >= bytes.len() {
        return Err(JsonParseError {
            message: "expected number".to_string(),
            offset: *i,
        });
    }
    if bytes[*i] == b'-' {
        *i += 1;
    }
    if *i >= bytes.len() {
        return Err(JsonParseError {
            message: "expected digit".to_string(),
            offset: *i,
        });
    }
    if bytes[*i] == b'0' {
        *i += 1;
        if *i < bytes.len() && (bytes[*i] as char).is_ascii_digit() {
            return Err(JsonParseError {
                message: "leading zero".to_string(),
                offset: start,
            });
        }
    } else {
        while *i < bytes.len() && (bytes[*i] as char).is_ascii_digit() {
            *i += 1;
        }
    }
    let has_frac = *i < bytes.len() && bytes[*i] == b'.';
    if has_frac {
        *i += 1;
        if *i >= bytes.len() || !(bytes[*i] as char).is_ascii_digit() {
            return Err(JsonParseError {
                message: "expected digit after decimal".to_string(),
                offset: *i,
            });
        }
        while *i < bytes.len() && (bytes[*i] as char).is_ascii_digit() {
            *i += 1;
        }
    }
    let has_exp = *i < bytes.len() && (bytes[*i] == b'e' || bytes[*i] == b'E');
    if has_exp {
        *i += 1;
        if *i < bytes.len() && (bytes[*i] == b'+' || bytes[*i] == b'-') {
            *i += 1;
        }
        if *i >= bytes.len() || !(bytes[*i] as char).is_ascii_digit() {
            return Err(JsonParseError {
                message: "expected digit in exponent".to_string(),
                offset: *i,
            });
        }
        while *i < bytes.len() && (bytes[*i] as char).is_ascii_digit() {
            *i += 1;
        }
    }
    let slice = &s.as_str()[start..*i];
    let n: f64 = slice.parse().map_err(|_| JsonParseError {
        message: "invalid number".to_string(),
        offset: start,
    })?;
    if !has_frac && !has_exp && n >= i32::MIN as f64 && n <= i32::MAX as f64 && n.fract() == 0.0 && !(n == 0.0 && n.is_sign_negative()) {
        Ok(Value::Int(n as i32))
    } else {
        Ok(Value::Number(n))
    }
}

#[cold]
#[inline(never)]
fn fail<T>(message: &str, offset: usize) -> Result<T, JsonParseError> {
    Err(JsonParseError { message: message.to_string(), offset })
}

/// Parses the value at `i`, which is inside `depth` others.
fn parse_value(s: &JsStr, i: &mut usize, depth: usize, heap: &mut Heap) -> Result<Value, JsonParseError> {
    skip_ws(s, i);
    let rest = &s.as_bytes()[*i..];
    let word = |text: &str, value: Value, i: &mut usize| {
        if !rest.starts_with(text.as_bytes()) {
            return fail("unexpected token", *i);
        }
        *i += text.len();
        Ok(value)
    };
    match rest.first() {
        None => fail("unexpected end", *i),
        Some(b'{' | b'[') if depth > DEEPEST => fail("values nest too deeply", *i),
        Some(b'{') => parse_object(s, i, depth, heap),
        Some(b'[') => parse_array(s, i, depth, heap),
        Some(b'"') => parse_text(s, i),
        Some(b't') => word("true", Value::Bool(true), i),
        Some(b'f') => word("false", Value::Bool(false), i),
        Some(b'n') => word("null", Value::Null, i),
        Some(b'-' | b'0'..=b'9') => parse_number(s, i),
        Some(_) => fail("unexpected token", *i),
    }
}

#[inline(never)]
fn parse_text(s: &JsStr, i: &mut usize) -> Result<Value, JsonParseError> {
    if let Some(text) = plain_string(s, i) {
        return Ok(Value::String(JsStr::from(text)));
    }
    parse_string(s, i).map(Value::String)
}

/// Whether the container goes on after one of its members, or `close` ends it.
fn goes_on(s: &JsStr, i: &mut usize, close: u8) -> Result<bool, JsonParseError> {
    skip_ws(s, i);
    let more = match s.as_bytes().get(*i) {
        Some(b',') => true,
        Some(byte) if *byte == close => false,
        Some(_) => return fail("expected comma or closing bracket", *i),
        None => return fail("unexpected end", *i),
    };
    *i += 1;
    Ok(more)
}

/// Whether the container just opened is closed right away.
fn is_empty(s: &JsStr, i: &mut usize, close: u8) -> bool {
    *i += 1;
    skip_ws(s, i);
    let empty = s.as_bytes().get(*i) == Some(&close);
    *i += usize::from(empty);
    empty
}

#[inline(never)]
fn parse_member(s: &JsStr, i: &mut usize, depth: usize, members: &mut PropertyMap, heap: &mut Heap) -> Result<(), JsonParseError> {
    skip_ws(s, i);
    let escaped;
    let key = match plain_string(s, i) {
        Some(key) => key,
        None => {
            escaped = parse_string(s, i)?;
            &escaped.carrier()
        }
    };
    skip_ws(s, i);
    if s.as_bytes().get(*i) != Some(&b':') {
        return fail("expected colon", *i);
    }
    *i += 1;
    let value = parse_value(s, i, depth + 1, heap)?;
    heap.charge(Heap::PROP_BYTES + key.len() + Heap::value_bytes(&value));
    members.insert(key, value);
    Ok(())
}

fn parse_object(s: &JsStr, i: &mut usize, depth: usize, heap: &mut Heap) -> Result<Value, JsonParseError> {
    let mut members = PropertyMap::new();
    if !is_empty(s, i, b'}') {
        loop {
            parse_member(s, i, depth, &mut members, heap)?;
            if !goes_on(s, i, b'}')? {
                break;
            }
        }
    }
    let object = heap.alloc_object();
    heap.fill_object(object, members);
    Ok(Value::Object(object))
}

fn parse_array(s: &JsStr, i: &mut usize, depth: usize, heap: &mut Heap) -> Result<Value, JsonParseError> {
    let mut elements = Vec::new();
    if !is_empty(s, i, b']') {
        loop {
            let value = parse_value(s, i, depth + 1, heap)?;
            heap.charge(Heap::value_bytes(&value));
            elements.push(value);
            if !goes_on(s, i, b']')? {
                break;
            }
        }
    }
    Ok(Value::Array(heap.alloc_array_of(elements)))
}

pub fn json_parse(s: &JsStr, heap: &mut Heap) -> Result<Value, JsonParseError> {
    let mut i = 0;
    let val = parse_value(s, &mut i, 0, heap)?;
    skip_ws(s, &mut i);
    if i < s.len() {
        return Err(JsonParseError {
            message: "trailing data".to_string(),
            offset: i,
        });
    }
    Ok(val)
}

fn write_quoted(text: &JsStr, out: &mut TextBuilder) {
    let s = text.as_str();
    out.push("\"");
    let lone = text.lone_list();
    let (mut plain, mut next) = (0, 0);
    for (at, byte) in s.bytes().enumerate() {
        let is_lone = byte == 0xEF && lone.get(next).is_some_and(|entry| entry.0 as usize == at);
        if at < plain || !(byte < b' ' || matches!(byte, b'"' | b'\\') || is_lone) {
            continue;
        }
        out.push(&s[plain..at]);
        plain = at + 1;
        match byte {
            b'"' => out.push("\\\""),
            b'\\' => out.push("\\\\"),
            0x08 => out.push("\\b"),
            0x0c => out.push("\\f"),
            b'\n' => out.push("\\n"),
            b'\r' => out.push("\\r"),
            b'\t' => out.push("\\t"),
            0xEF => {
                out.push(&format!("\\u{:04x}", lone[next].1));
                next += 1;
                plain = at + 3;
            }
            _ => out.push(&format!("\\u{byte:04x}")),
        }
    }
    out.push(&s[plain..]);
    out.push("\"");
}

#[derive(Debug)]
pub struct JsonStringifyError {
    pub circular: bool,
}

fn write_scalar(value: &Value, out: &mut TextBuilder) {
    match value {
        Value::Bool(true) => out.push("true"),
        Value::Bool(false) => out.push("false"),
        Value::Int(n) if (0..10).contains(n) => out.push(&"0123456789"[*n as usize..*n as usize + 1]),
        Value::Int(n) => out.push(&n.to_string()),
        Value::Number(n) if n.is_finite() => out.push(&super::value::number_to_js_string(*n)),
        Value::String(s) => write_quoted(s, out),
        _ => out.push("null"),
    }
}

/// Writes `v`; `false`, with nothing written, for what JSON leaves out.
fn write_json(v: &Value, heap: &Heap, seen: &mut HashSet<(bool, usize)>, out: &mut TextBuilder) -> Result<bool, JsonStringifyError> {
    if seen.len() > DEEPEST {
        refuse_depth();
        return Ok(false);
    }
    match v {
        Value::Null | Value::Bool(_) | Value::Int(_) | Value::Number(_) | Value::String(_) => write_scalar(v, out),
        Value::Object(id) if heap.object_has_own_property(*id, "__liora_raw_json") => {
            if let Value::String(text) = heap.get_prop(*id, "rawJSON") {
                out.push_js(&text);
            }
        }
        Value::Object(id) => {
            if !seen.insert((false, *id)) {
                return Err(JsonStringifyError { circular: true });
            }
            out.push("{");
            let mut first = true;
            for key in heap.object_keys(*id) {
                if out.is_full() {
                    break;
                }
                let before = out.len();
                if !first {
                    out.push(",");
                }
                write_quoted(&JsStr::from_carrier(&key), out);
                out.push(":");
                if let Ok(true) = write_json(&heap.get_prop(*id, &key), heap, seen, out) {
                    first = false;
                } else {
                    out.truncate(before);
                }
            }
            out.push("}");
            seen.remove(&(false, *id));
        }
        Value::Array(id) => {
            if !seen.insert((true, *id)) {
                return Err(JsonStringifyError { circular: true });
            }
            out.push("[");
            for (index, v) in heap.array_elements(*id).unwrap_or(&[]).iter().enumerate() {
                if out.is_full() {
                    break;
                }
                if index > 0 {
                    out.push(",");
                }
                if !write_json(v, heap, seen, out)? {
                    out.push("null");
                }
            }
            out.push("]");
            seen.remove(&(true, *id));
        }
        _ => return Ok(false),
    }
    Ok(true)
}

pub fn json_stringify(v: &Value, heap: &Heap) -> Result<Option<String>, JsonStringifyError> {
    let mut out = TextBuilder::default();
    Ok(write_json(v, heap, &mut HashSet::default(), &mut out)?.then(|| out.finish()))
}

/// Writes a value whose serializing runs no script: `Some(false)` for what JSON leaves out, `None`
/// for everything that may be more than plain data. `within` has the containers around it.
fn write_plain(value: &Value, heap: &Heap, within: &mut Vec<Value>, out: &mut TextBuilder) -> Option<bool> {
    const DEEPEST_PLAIN: usize = 256;
    match value {
        Value::Undefined | Value::Symbol(_) => return Some(false),
        Value::Null | Value::Bool(_) | Value::Int(_) | Value::Number(_) | Value::String(_) => write_scalar(value, out),
        Value::Array(id) => {
            let elements = heap.plain_elements(*id)?;
            enter(value, heap, within, DEEPEST_PLAIN)?;
            out.push("[");
            for (index, element) in elements.iter().enumerate() {
                if index > 0 {
                    out.push(",");
                }
                if !write_plain(element, heap, within, out)? {
                    out.push("null");
                }
            }
            out.push("]");
            within.pop();
        }
        Value::Object(id) => {
            let members = heap.plain_members(*id)?;
            enter(value, heap, within, DEEPEST_PLAIN)?;
            out.push("{");
            let mut first = true;
            for (key, member, attrs) in members.iter_with_attrs() {
                use crate::runtime::builtins::internal;
                if internal::is_internal_key(key) || key.starts_with("Symbol.") {
                    return None;
                }
                if internal::is_symbol_property_key(key) {
                    continue;
                }
                if attrs & super::heap::property_map::attr::ENUMERABLE == 0 || matches!(member, Value::Undefined | Value::Symbol(_)) {
                    continue;
                }
                if !first {
                    out.push(",");
                }
                first = false;
                if key.bytes().all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'"' | b'\\')) {
                    out.push("\"");
                    out.push(key);
                    out.push("\"");
                } else {
                    write_quoted(&JsStr::from_carrier(key), out);
                }
                out.push(":");
                write_plain(member, heap, within, out)?;
            }
            out.push("}");
            within.pop();
        }
        _ => return None,
    }
    (!out.is_full()).then_some(true)
}

fn enter(value: &Value, heap: &Heap, within: &mut Vec<Value>, deepest: usize) -> Option<()> {
    if within.len() >= deepest || within.contains(value) || !heap.lacks_to_json(value) {
        return None;
    }
    within.push(value.clone());
    Some(())
}

/// The JSON text of plain data: `None` when a walk that can run script has to write it.
pub(crate) fn plain_json(value: &Value, heap: &Heap) -> Option<String> {
    let mut out = TextBuilder::default();
    write_plain(value, heap, &mut Vec::new(), &mut out)?.then(|| out.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_parse_number() {
        let mut heap = Heap::new();
        let v = json_parse(&JsStr::from("42"), &mut heap).expect("parse");
        assert!(matches!(v, Value::Int(42)));
    }

    #[test]
    fn json_parse_object() {
        let mut heap = Heap::new();
        let v = json_parse(&JsStr::from(r#"{"a":1,"b":2}"#), &mut heap).expect("parse");
        let id = v.as_object_id().expect("object");
        assert_eq!(heap.get_prop(id, "a").to_i64(), 1);
        assert_eq!(heap.get_prop(id, "b").to_i64(), 2);
    }

    #[test]
    fn json_parse_object_with_utf8_string() {
        let mut heap = Heap::new();
        let value = json_parse(&JsStr::from(r#"{"text":"h\u00e9llo ☕"}"#), &mut heap).expect("parse");
        let object_id = value.as_object_id().expect("object");
        assert_eq!(
            heap.get_prop(object_id, "text"),
            Value::String(JsStr::from("héllo ☕".to_string()))
        );
    }

    #[test]
    fn json_parse_surrogate_pair() {
        let mut heap = Heap::new();
        let value = json_parse(&JsStr::from(r#"{"emoji":"\ud83d\ude00"}"#), &mut heap).expect("parse");
        let object_id = value.as_object_id().expect("object");
        assert_eq!(
            heap.get_prop(object_id, "emoji"),
            Value::String(JsStr::from("😀".to_string()))
        );
    }

    #[test]
    fn json_stringify_uses_js_number_format() {
        let heap = Heap::new();
        assert_eq!(json_stringify(&Value::Number(1e21), &heap).unwrap().as_deref(), Some("1e+21"));
        assert_eq!(json_stringify(&Value::Number(-0.0), &heap).unwrap().as_deref(), Some("0"));
    }

    #[test]
    fn json_stringify_tells_object_from_array_with_same_index() {
        let mut heap = Heap::new();
        let mut object = heap.alloc_object();
        let mut array = heap.alloc_array();
        while object != array {
            if object < array {
                object = heap.alloc_object();
            } else {
                array = heap.alloc_array();
            }
        }
        heap.array_push(array, Value::Int(1));
        heap.set_prop(object, "n", Value::Array(array));
        assert_eq!(json_stringify(&Value::Object(object), &heap).unwrap().as_deref(), Some(r#"{"n":[1]}"#));
    }

    #[test]
    fn json_stringify_roundtrip() {
        let heap = Heap::new();
        let s = json_stringify(&Value::Int(42), &heap)
            .expect("stringify err")
            .expect("some");
        assert_eq!(s, "42");
    }

    #[test]
    fn plain_data_is_written_as_the_full_walk_writes_it() {
        let (printed, _) = crate::realm::probe::run(
            "const o = { b: [1, undefined, , 'q\\n'], a: { x: -0, y: NaN }, 1: true, u: undefined, [Symbol()]: 1 }, same = (k, v) => v;
            const out = [JSON.stringify(o) === JSON.stringify(o, same), JSON.stringify(o)];
            const loop = {}; loop.me = [loop]; try { JSON.stringify(loop); } catch (e) { out.push(e.name); }
            out.push(JSON.stringify([{ toJSON: () => 1 }, new Date(0), Object(Symbol()), { get g() { return 2; } }]));
            out.push(Object.keys(JSON.parse('{\"b\":1,\"2\":1,\"__proto__\":1,\"b\":3}')).join()); return out.join('|');",
        );
        assert_eq!(printed, r#"true|{"1":true,"b":[1,null,null,"q\n"],"a":{"x":0,"y":null}}|TypeError|[1,"1970-01-01T00:00:00.000Z",{},{"g":2}]|2,b,__proto__"#);
    }
}
