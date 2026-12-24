use crate::runtime::js_str::{JsStr, TextBuilder};
use super::{Heap, Value};
use crate::fast_hash::HashSet;

#[derive(Debug)]
pub struct JsonParseError {
    pub message: String,
    pub offset: usize,
}

fn skip_ws(s: &str, i: &mut usize) {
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

fn parse_string(s: &str, i: &mut usize) -> Result<String, JsonParseError> {
    let bytes = s.as_bytes();
    if *i >= bytes.len() || bytes[*i] != b'"' {
        return Err(JsonParseError {
            message: "expected string".to_string(),
            offset: *i,
        });
    }
    *i += 1;
    let mut out = String::new();
    while *i < bytes.len() {
        let b = bytes[*i];
        if b == b'"' {
            *i += 1;
            return Ok(out);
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
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'/' => out.push('/'),
                b'b' => out.push('\u{0008}'),
                b'f' => out.push('\u{000C}'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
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

                    if (0xD800..=0xDBFF).contains(&code_unit) {
                        if *i + 6 > bytes.len() || bytes[*i] != b'\\' || bytes[*i + 1] != b'u' {
                            return Err(JsonParseError {
                                message: "invalid unicode surrogate pair".to_string(),
                                offset: *i,
                            });
                        }
                        *i += 2;
                        let low_code_unit =
                            parse_u16_escape(bytes, *i).ok_or_else(|| JsonParseError {
                                message: "invalid unicode escape".to_string(),
                                offset: *i,
                            })?;
                        *i += 4;
                        if !(0xDC00..=0xDFFF).contains(&low_code_unit) {
                            return Err(JsonParseError {
                                message: "invalid unicode surrogate pair".to_string(),
                                offset: *i - 4,
                            });
                        }
                        let code_point = 0x10000u32
                            + (((code_unit as u32 - 0xD800) << 10)
                                | (low_code_unit as u32 - 0xDC00));
                        if let Some(ch) = char::from_u32(code_point) {
                            out.push(ch);
                        } else {
                            return Err(JsonParseError {
                                message: "invalid unicode code point".to_string(),
                                offset: *i - 10,
                            });
                        }
                    } else if (0xDC00..=0xDFFF).contains(&code_unit) {
                        return Err(JsonParseError {
                            message: "invalid unicode code point".to_string(),
                            offset: *i - 4,
                        });
                    } else if let Some(ch) = char::from_u32(code_unit as u32) {
                        out.push(ch);
                    } else {
                        return Err(JsonParseError {
                            message: "invalid unicode code point".to_string(),
                            offset: *i - 4,
                        });
                    }
                }
                _ => {
                    return Err(JsonParseError {
                        message: "invalid escape sequence".to_string(),
                        offset: *i - 1,
                    });
                }
            }
        } else {
            let Some(ch) = s[*i..].chars().next() else {
                break;
            };
            if ch <= '\u{001F}' {
                return Err(JsonParseError {
                    message: "unescaped control character".to_string(),
                    offset: *i,
                });
            }
            out.push(ch);
            *i += ch.len_utf8();
        }
    }
    Err(JsonParseError {
        message: "unclosed string".to_string(),
        offset: *i,
    })
}

fn parse_number(s: &str, i: &mut usize) -> Result<Value, JsonParseError> {
    let start = *i;
    let bytes = s.as_bytes();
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
    let slice = &s[start..*i];
    let n: f64 = slice.parse().map_err(|_| JsonParseError {
        message: "invalid number".to_string(),
        offset: start,
    })?;
    if !has_frac && !has_exp && n >= i32::MIN as f64 && n <= i32::MAX as f64 && n.fract() == 0.0 {
        Ok(Value::Int(n as i32))
    } else {
        Ok(Value::Number(n))
    }
}

fn parse_value(s: &str, i: &mut usize, heap: &mut Heap) -> Result<Value, JsonParseError> {
    skip_ws(s, i);
    if *i >= s.len() {
        return Err(JsonParseError {
            message: "unexpected end".to_string(),
            offset: *i,
        });
    }
    let bytes = s.as_bytes();
    match bytes[*i] {
        b'"' => {
            let str_val = parse_string(s, i)?;
            Ok(Value::String(JsStr::from(str_val)))
        }
        b'{' => {
            *i += 1;
            skip_ws(s, i);
            let obj_id = heap.alloc_object();
            if *i < bytes.len() && bytes[*i] == b'}' {
                *i += 1;
                return Ok(Value::Object(obj_id));
            }
            loop {
                skip_ws(s, i);
                let key = parse_string(s, i)?;
                skip_ws(s, i);
                if *i >= bytes.len() || bytes[*i] != b':' {
                    return Err(JsonParseError {
                        message: "expected colon".to_string(),
                        offset: *i,
                    });
                }
                *i += 1;
                skip_ws(s, i);
                let val = parse_value(s, i, heap)?;
                heap.set_prop(obj_id, &key, val);
                skip_ws(s, i);
                if *i >= bytes.len() {
                    return Err(JsonParseError {
                        message: "unexpected end in object".to_string(),
                        offset: *i,
                    });
                }
                if bytes[*i] == b'}' {
                    *i += 1;
                    break;
                }
                if bytes[*i] != b',' {
                    return Err(JsonParseError {
                        message: "expected comma or closing brace".to_string(),
                        offset: *i,
                    });
                }
                *i += 1;
            }
            Ok(Value::Object(obj_id))
        }
        b'[' => {
            *i += 1;
            skip_ws(s, i);
            let arr_id = heap.alloc_array();
            if *i < bytes.len() && bytes[*i] == b']' {
                *i += 1;
                return Ok(Value::Array(arr_id));
            }
            loop {
                skip_ws(s, i);
                let val = parse_value(s, i, heap)?;
                heap.array_push(arr_id, val);
                skip_ws(s, i);
                if *i >= bytes.len() {
                    return Err(JsonParseError {
                        message: "unexpected end in array".to_string(),
                        offset: *i,
                    });
                }
                if bytes[*i] == b']' {
                    *i += 1;
                    break;
                }
                if bytes[*i] != b',' {
                    return Err(JsonParseError {
                        message: "expected comma or closing bracket".to_string(),
                        offset: *i,
                    });
                }
                *i += 1;
            }
            Ok(Value::Array(arr_id))
        }
        b't' => {
            if *i + 4 <= s.len() && &s[*i..*i + 4] == "true" {
                *i += 4;
                Ok(Value::Bool(true))
            } else {
                Err(JsonParseError {
                    message: "expected true".to_string(),
                    offset: *i,
                })
            }
        }
        b'f' => {
            if *i + 5 <= s.len() && &s[*i..*i + 5] == "false" {
                *i += 5;
                Ok(Value::Bool(false))
            } else {
                Err(JsonParseError {
                    message: "expected false".to_string(),
                    offset: *i,
                })
            }
        }
        b'n' => {
            if *i + 4 <= s.len() && &s[*i..*i + 4] == "null" {
                *i += 4;
                Ok(Value::Null)
            } else {
                Err(JsonParseError {
                    message: "expected null".to_string(),
                    offset: *i,
                })
            }
        }
        b'-' | b'0'..=b'9' => parse_number(s, i),
        _ => Err(JsonParseError {
            message: "unexpected token".to_string(),
            offset: *i,
        }),
    }
}

pub fn json_parse(s: &str, heap: &mut Heap) -> Result<Value, JsonParseError> {
    let mut i = 0;
    let val = parse_value(s, &mut i, heap)?;
    skip_ws(s, &mut i);
    if i < s.len() {
        return Err(JsonParseError {
            message: "trailing data".to_string(),
            offset: i,
        });
    }
    Ok(val)
}

fn write_quoted(s: &str, out: &mut TextBuilder) {
    out.push("\"");
    let mut plain = 0;
    for (at, byte) in s.bytes().enumerate().filter(|(_, byte)| *byte < b' ' || matches!(byte, b'"' | b'\\')) {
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

/// Writes `v`; `false`, with nothing written, for what JSON leaves out.
fn write_json(v: &Value, heap: &Heap, seen: &mut HashSet<usize>, out: &mut TextBuilder) -> Result<bool, JsonStringifyError> {
    match v {
        Value::Null => out.push("null"),
        Value::Bool(b) => out.push(if *b { "true" } else { "false" }),
        Value::Int(n) => out.push(&n.to_string()),
        Value::Number(n) if n.is_finite() => out.push(&super::value::number_to_js_string(*n)),
        Value::Number(_) => out.push("null"),
        Value::String(s) => write_quoted(s, out),
        Value::Object(id) => {
            if !seen.insert(*id) {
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
                write_quoted(&key, out);
                out.push(":");
                if let Ok(true) = write_json(&heap.get_prop(*id, &key), heap, seen, out) {
                    first = false;
                } else {
                    out.truncate(before);
                }
            }
            out.push("}");
            seen.remove(id);
        }
        Value::Array(id) => {
            if !seen.insert(*id) {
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
            seen.remove(id);
        }
        _ => return Ok(false),
    }
    Ok(true)
}

pub fn json_stringify(v: &Value, heap: &Heap) -> Result<Option<String>, JsonStringifyError> {
    let mut out = TextBuilder::default();
    Ok(write_json(v, heap, &mut HashSet::default(), &mut out)?.then(|| out.finish()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_parse_number() {
        let mut heap = Heap::new();
        let v = json_parse("42", &mut heap).expect("parse");
        assert!(matches!(v, Value::Int(42)));
    }

    #[test]
    fn json_parse_object() {
        let mut heap = Heap::new();
        let v = json_parse(r#"{"a":1,"b":2}"#, &mut heap).expect("parse");
        let id = v.as_object_id().expect("object");
        assert_eq!(heap.get_prop(id, "a").to_i64(), 1);
        assert_eq!(heap.get_prop(id, "b").to_i64(), 2);
    }

    #[test]
    fn json_parse_object_with_utf8_string() {
        let mut heap = Heap::new();
        let value = json_parse(r#"{"text":"h\u00e9llo ☕"}"#, &mut heap).expect("parse");
        let object_id = value.as_object_id().expect("object");
        assert_eq!(
            heap.get_prop(object_id, "text"),
            Value::String(JsStr::from("héllo ☕".to_string()))
        );
    }

    #[test]
    fn json_parse_surrogate_pair() {
        let mut heap = Heap::new();
        let value = json_parse(r#"{"emoji":"\ud83d\ude00"}"#, &mut heap).expect("parse");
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
    fn json_stringify_roundtrip() {
        let heap = Heap::new();
        let s = json_stringify(&Value::Int(42), &heap)
            .expect("stringify err")
            .expect("some");
        assert_eq!(s, "42");
    }
}
