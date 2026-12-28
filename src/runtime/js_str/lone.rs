//! Lone surrogates in names that are kept as `str`.
//!
//! A `str` cannot hold one, so where text travels as `String` (literals in the syntax tree,
//! property keys, symbol descriptions) a lone surrogate is written as [`MARK`] followed by a
//! private use character, and `MARK` itself is doubled. Text without either is unchanged.
use super::{JsStr, TextBuilder};
use std::borrow::Cow;

pub const MARK: char = '\u{10FFFF}';

thread_local! {
    static SOURCE_IS_CARRIER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `parse` on source text that is itself a carrier, because it held lone surrogates: its
/// `MARK`s are already doubled.
pub fn with_carrier_source<T>(carrier: bool, parse: impl FnOnce() -> T) -> T {
    let before = SOURCE_IS_CARRIER.replace(carrier);
    let result = parse();
    SOURCE_IS_CARRIER.set(before);
    result
}

/// The text of a piece of source, as a string value would hold it.
pub fn source_text(text: &str) -> JsStr {
    if SOURCE_IS_CARRIER.get() { decode(text) } else { JsStr::from(text) }
}

const FIRST: u32 = 0xE000;

/// Writes a character that is itself to a carrier.
pub fn push_char(out: &mut String, character: char) {
    if character == MARK && !SOURCE_IS_CARRIER.get() {
        out.push(MARK);
    }
    out.push(character);
}

/// Source text as a carrier.
pub fn escape_plain(text: &str) -> Cow<'_, str> {
    if text.contains(MARK) && !SOURCE_IS_CARRIER.get() { Cow::Owned(text.replace(MARK, "\u{10FFFF}\u{10FFFF}")) } else { Cow::Borrowed(text) }
}

/// Writes the lone surrogate `unit` to a carrier.
pub fn push_lone(out: &mut String, unit: u32) {
    out.push(MARK);
    out.push(char::from_u32(FIRST + unit - 0xD800).unwrap_or(MARK));
}

pub fn encode(text: &JsStr) -> Cow<'_, str> {
    let plain = text.as_str();
    if !text.has_lone() && !plain.contains(MARK) {
        return Cow::Borrowed(plain);
    }
    let lone = text.lone_list();
    let mut next = 0;
    let mut out = String::with_capacity(plain.len() + 8);
    for (at, character) in plain.char_indices() {
        if character == '\u{FFFD}' && lone.get(next).is_some_and(|entry| entry.0 as usize == at) {
            out.push(MARK);
            out.push(char::from_u32(FIRST + u32::from(lone[next].1) - 0xD800).unwrap_or(MARK));
            next += 1;
        } else if character == MARK {
            out.push(MARK);
            out.push(MARK);
        } else {
            out.push(character);
        }
    }
    Cow::Owned(out)
}

pub fn decode(carrier: &str) -> JsStr {
    if !carrier.contains(MARK) {
        return JsStr::from(carrier);
    }
    let mut text = TextBuilder::default();
    let mut characters = carrier.chars().peekable();
    let mut plain = String::new();
    while let Some(character) = characters.next() {
        if character != MARK {
            plain.push(character);
            continue;
        }
        text.push(&plain);
        plain.clear();
        match characters.next() {
            Some(MARK) | None => plain.push(MARK),
            Some(code) => text.push_unit((0xD800 + (u32::from(code) - FIRST)) as u16),
        }
    }
    text.push(&plain);
    text.finish_js()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carriers_round_trip() {
        let mut text = TextBuilder::default();
        text.push("a\u{10FFFF}b\u{FFFD}");
        text.push_unit(0xD800);
        text.push("\u{E000}");
        text.push_unit(0xDFFF);
        let text = text.finish_js();
        assert!(text.has_lone());
        let carrier = encode(&text).into_owned();
        assert_eq!(decode(&carrier), text);
        assert_ne!(encode(&JsStr::from_unit(0xD800)), encode(&JsStr::from_unit(0xD801)));
        assert_eq!(encode(&JsStr::from("plain")), "plain");
    }
}
