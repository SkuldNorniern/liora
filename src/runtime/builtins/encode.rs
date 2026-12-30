//! encodeURI, encodeURIComponent, decodeURI, decodeURIComponent - percent-encode/decode URI.
use crate::runtime::JsStr;
use super::BuiltinError;
use crate::runtime::js_str::TextBuilder;
use crate::runtime::Value;

const DECODE_URI_RESERVED: &[u8] = b";,/?:@&=+$#";
const HEX: &[u8; 16] = b"0123456789ABCDEF";

fn push_percent_encoded(out: &mut String, b: u8) {
    out.push('%');
    out.push(HEX[(b >> 4) as usize] as char);
    out.push(HEX[(b & 0xf) as usize] as char);
}

fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    let mut buf = [0u8; 4];
    for c in s.chars() {
        match c {
            'A'..='Z'
            | 'a'..='z'
            | '0'..='9'
            | '-'
            | '_'
            | '.'
            | '!'
            | '~'
            | '*'
            | '\''
            | '('
            | ')' => {
                out.push(c);
            }
            _ => {
                for b in c.encode_utf8(&mut buf).as_bytes() {
                    push_percent_encoded(&mut out, *b);
                }
            }
        }
    }
    out
}

fn encode_uri(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    let mut buf = [0u8; 4];
    for c in s.chars() {
        match c {
            'A'..='Z'
            | 'a'..='z'
            | '0'..='9'
            | '-'
            | '_'
            | '.'
            | '!'
            | '~'
            | '*'
            | '\''
            | '('
            | ')'
            | ';'
            | ','
            | '/'
            | '?'
            | ':'
            | '@'
            | '&'
            | '='
            | '+'
            | '$'
            | '#' => {
                out.push(c);
            }
            _ => {
                for b in c.encode_utf8(&mut buf).as_bytes() {
                    push_percent_encoded(&mut out, *b);
                }
            }
        }
    }
    out
}

fn malformed(ctx: &mut super::BuiltinContext) -> BuiltinError {
    BuiltinError::Throw(super::error::uri_error(&[Value::String(JsStr::from("URI malformed".to_string()))], ctx.heap))
}

pub fn encode_uri_builtin(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, BuiltinError> {
    let text = args.first().map(Value::text).unwrap_or_default();
    if text.has_lone() {
        return Err(malformed(ctx));
    }
    Ok(Value::String(JsStr::from(encode_uri(&text))))
}

pub fn encode_uri_component_builtin(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, BuiltinError> {
    let text = args.first().map(Value::text).unwrap_or_default();
    if text.has_lone() {
        return Err(malformed(ctx));
    }
    Ok(Value::String(JsStr::from(encode_uri_component(&text))))
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'A'..=b'F' => Some(b - b'A' + 10),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

fn decode_uri_impl(text: &JsStr, decode_reserved: bool) -> Result<JsStr, ()> {
    if !text.contains('%') {
        return Ok(text.clone());
    }
    let units = text.to_units();
    let escaped = |at: usize| -> Result<u8, ()> {
        if units.get(at) != Some(&u16::from(b'%')) {
            return Err(());
        }
        let digit = |at: usize| units.get(at).and_then(|&unit| u8::try_from(unit).ok()).and_then(hex_digit).ok_or(());
        Ok((digit(at + 1)? << 4) | digit(at + 2)?)
    };
    let mut out = TextBuilder::default();
    let mut i = 0;
    while i < units.len() {
        if units[i] != u16::from(b'%') {
            out.push_unit(units[i]);
            i += 1;
            continue;
        }
        let first = escaped(i)?;
        if first < 0x80 {
            if !decode_reserved && DECODE_URI_RESERVED.contains(&first) {
                (i..i + 3).for_each(|at| out.push_unit(units[at]));
            } else {
                out.push(&char::from(first).to_string());
            }
            i += 3;
            continue;
        }
        let extra = match first {
            0xC0..=0xDF => 1,
            0xE0..=0xEF => 2,
            0xF0..=0xF7 => 3,
            _ => return Err(()),
        };
        let mut bytes = vec![first];
        for k in 1..=extra {
            bytes.push(escaped(i + 3 * k)?);
        }
        let character = std::str::from_utf8(&bytes).map_err(|_| ())?;
        out.push(character);
        i += 3 * (extra + 1);
    }
    Ok(out.finish_js())
}

pub fn decode_uri_builtin(
    args: &[Value],
    ctx: &mut super::BuiltinContext,
) -> Result<Value, BuiltinError> {
    let s = args.first().map(Value::text).unwrap_or_default();
    decode_uri_impl(&s, false).map(Value::String).map_err(|_| malformed(ctx))
}

pub fn decode_uri_component_builtin(
    args: &[Value],
    ctx: &mut super::BuiltinContext,
) -> Result<Value, BuiltinError> {
    let s = args.first().map(Value::text).unwrap_or_default();
    decode_uri_impl(&s, true).map(Value::String).map_err(|_| malformed(ctx))
}

#[inline(always)]
fn is_legacy_escape_unescaped_ascii(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'@' | b'*' | b'_' | b'+' | b'-' | b'.' | b'/')
}

pub fn escape_builtin(args: &[Value], _heap: &mut crate::runtime::Heap) -> Value {
    let s = args.first().map(Value::text).unwrap_or_else(|| JsStr::from("undefined"));
    let mut out = String::with_capacity(s.len() * 3);

    for unit in s.to_units() {
        if unit <= 0xFF {
            let b = unit as u8;
            if is_legacy_escape_unescaped_ascii(b) {
                out.push(b as char);
            } else {
                push_percent_encoded(&mut out, b);
            }
        } else {
            out.push('%');
            out.push('u');
            out.push(HEX[((unit >> 12) & 0xF) as usize] as char);
            out.push(HEX[((unit >> 8) & 0xF) as usize] as char);
            out.push(HEX[((unit >> 4) & 0xF) as usize] as char);
            out.push(HEX[(unit & 0xF) as usize] as char);
        }
    }

    Value::String(JsStr::from(out))
}

pub fn unescape_builtin(args: &[Value], _heap: &mut crate::runtime::Heap) -> Value {
    let units = args.first().map(Value::text).unwrap_or_else(|| JsStr::from("undefined")).to_units();
    let digit = |at: usize| units.get(at).and_then(|&unit| u8::try_from(unit).ok()).and_then(hex_digit);
    let mut out_units: Vec<u16> = Vec::with_capacity(units.len());
    let mut i = 0usize;
    while i < units.len() {
        if units[i] == u16::from(b'%') {
            if units.get(i + 1) == Some(&0x75)
                && let (Some(a), Some(b), Some(c), Some(d)) = (digit(i + 2), digit(i + 3), digit(i + 4), digit(i + 5))
            {
                out_units.push((u16::from(a) << 12) | (u16::from(b) << 8) | (u16::from(c) << 4) | u16::from(d));
                i += 6;
                continue;
            }
            if let (Some(hi), Some(lo)) = (digit(i + 1), digit(i + 2)) {
                out_units.push(u16::from((hi << 4) | lo));
                i += 3;
                continue;
            }
        }
        out_units.push(units[i]);
        i += 1;
    }
    Value::String(JsStr::from_units(&out_units))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_percent_throws() {
        for text in ["%", "%A", "%1", "%ED%A0%80", "%C3"] {
            assert!(decode_uri_impl(&JsStr::from(text), true).is_err(), "{text}");
        }
    }

    #[test]
    fn decode_valid() {
        assert_eq!(decode_uri_impl(&JsStr::from("%41"), true).unwrap(), "A");
        assert_eq!(decode_uri_impl(&JsStr::from("a%42c"), true).unwrap(), "aBc");
        assert_eq!(decode_uri_impl(&JsStr::from("%E2%82%AC"), true).unwrap(), "€");
        assert_eq!(decode_uri_impl(&JsStr::from("%2F"), false).unwrap(), "%2F");
    }

    #[test]
    fn legacy_escape_roundtrip_ascii() {
        let mut heap = crate::runtime::Heap::new();
        let escaped = escape_builtin(&[Value::String(JsStr::from("a b".to_string()))], &mut heap);
        assert_eq!(escaped, Value::String(JsStr::from("a%20b".to_string())));
        let unescaped = unescape_builtin(&[Value::String(JsStr::from("a%20b".to_string()))], &mut heap);
        assert_eq!(unescaped, Value::String(JsStr::from("a b".to_string())));
    }

    #[test]
    fn legacy_escape_unicode_uses_u_prefix() {
        let mut heap = crate::runtime::Heap::new();
        let escaped = escape_builtin(&[Value::String(JsStr::from("\u{0100}".to_string()))], &mut heap);
        assert_eq!(escaped, Value::String(JsStr::from("%u0100".to_string())));
    }
}
