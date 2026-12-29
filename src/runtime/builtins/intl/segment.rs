//! `Intl.Segmenter`: boundaries of graphemes, words and sentences after UAX 29.
use crate::runtime::regex::data::property;
use crate::runtime::regex::set::Ranges;
use std::sync::OnceLock;

fn class(name: &str, value: Option<&str>) -> Ranges {
    property(name, value).unwrap_or_default()
}

fn has(ranges: &Ranges, c: char) -> bool {
    let c = c as u32;
    ranges.binary_search_by(|&(lo, hi)| if c < lo { std::cmp::Ordering::Greater } else if c > hi { std::cmp::Ordering::Less } else { std::cmp::Ordering::Equal }).is_ok()
}

struct Tables {
    extend: Ranges,
    spacing: Ranges,
    pictographic: Ranges,
    regional: Ranges,
    letter: Ranges,
    mark: Ranges,
    number: Ranges,
    katakana: Ranges,
    ideograph: Ranges,
    control: Ranges,
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| Tables {
        extend: class("Grapheme_Extend", None),
        spacing: class("General_Category", Some("Mc")),
        pictographic: class("Extended_Pictographic", None),
        regional: class("Regional_Indicator", None),
        letter: class("General_Category", Some("L")),
        mark: class("General_Category", Some("M")),
        number: class("General_Category", Some("Nd")),
        katakana: class("Script", Some("Katakana")),
        ideograph: class("Ideographic", None),
        control: class("General_Category", Some("Cc")),
    })
}

fn hangul(c: char) -> u8 {
    match c as u32 {
        0x1100..=0x115F | 0xA960..=0xA97C => 1,
        0x1160..=0x11A7 | 0xD7B0..=0xD7C6 => 2,
        0x11A8..=0x11FF | 0xD7CB..=0xD7FB => 3,
        0xAC00..=0xD7A3 => {
            if (c as u32 - 0xAC00) % 28 == 0 { 4 } else { 5 }
        }
        _ => 0,
    }
}

fn grapheme_breaks(chars: &[char]) -> Vec<usize> {
    let t = tables();
    let mut out = vec![0];
    let mut regional_run = 0;
    for i in 1..chars.len() {
        let (a, b) = (chars[i - 1], chars[i]);
        regional_run = if has(&t.regional, a) { regional_run + 1 } else { 0 };
        let join = if a == '\r' && b == '\n' {
            true
        } else if a == '\r' || a == '\n' || b == '\r' || b == '\n' || has(&t.control, a) || has(&t.control, b) {
            false
        } else if has(&t.extend, b) || b == '\u{200d}' || has(&t.spacing, b) || ('\u{1f3fb}'..='\u{1f3ff}').contains(&b) {
            true
        } else if a == '\u{200d}' && has(&t.pictographic, b) {
            let mut j = i - 1;
            while j > 0 && (chars[j - 1] == '\u{200d}' || has(&t.extend, chars[j - 1]) || ('\u{1f3fb}'..='\u{1f3ff}').contains(&chars[j - 1])) {
                j -= 1;
            }
            j > 0 && has(&t.pictographic, chars[j - 1])
        } else if has(&t.regional, a) && has(&t.regional, b) {
            regional_run % 2 == 1
        } else {
            matches!((hangul(a), hangul(b)), (1, 1 | 2 | 4 | 5) | (2 | 4, 2 | 3) | (3 | 5, 3))
        };
        if !join {
            out.push(i);
        }
    }
    out
}

fn word_char(t: &Tables, c: char) -> bool {
    has(&t.letter, c) || has(&t.number, c) || has(&t.mark, c) || c == '_'
}

fn word_breaks(chars: &[char]) -> Vec<(usize, bool)> {
    let t = tables();
    let clusters = grapheme_breaks(chars);
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for (k, &start) in clusters.iter().enumerate() {
        spans.push((start, clusters.get(k + 1).copied().unwrap_or(chars.len())));
    }
    let first = |s: usize| chars[s];
    let mut out: Vec<(usize, usize, bool)> = Vec::new();
    let mut k = 0;
    while k < spans.len() {
        let (start, _) = spans[k];
        let c = first(start);
        let mut end_k = k;
        let mut wordlike = false;
        if c.is_whitespace() && c != '\n' && c != '\r' && c != '\u{2028}' && c != '\u{2029}' {
            while end_k + 1 < spans.len() && first(spans[end_k + 1].0).is_whitespace() && !"\n\r\u{2028}\u{2029}".contains(first(spans[end_k + 1].0)) {
                end_k += 1;
            }
        } else if has(&t.ideograph, c) && !has(&t.katakana, c) {
            wordlike = true;
        } else if has(&t.katakana, c) {
            wordlike = true;
            while end_k + 1 < spans.len() && (has(&t.katakana, first(spans[end_k + 1].0)) || first(spans[end_k + 1].0) == 'ー') {
                end_k += 1;
            }
        } else if word_char(t, c) {
            wordlike = has(&t.letter, c) || has(&t.number, c) || c == '_';
            while end_k + 1 < spans.len() {
                let n = first(spans[end_k + 1].0);
                let after = spans.get(end_k + 2).map(|s| first(s.0));
                let prev = first(spans[end_k].0);
                let ideo = |x: char| has(&t.ideograph, x) || has(&t.katakana, x);
                if word_char(t, n) && !ideo(n) {
                    end_k += 1;
                } else if matches!(n, '\'' | '.' | ':' | '\u{b7}' | '\u{2019}' | '\u{2018}') && after.is_some_and(|a| has(&t.letter, a) && has(&t.letter, prev)) {
                    end_k += 2;
                } else if matches!(n, ',' | '.' | ';' | '\'') && after.is_some_and(|a| has(&t.number, a) && has(&t.number, prev)) {
                    end_k += 2;
                } else {
                    break;
                }
            }
        }
        out.push((start, spans[end_k].1, wordlike));
        k = end_k + 1;
    }
    out.into_iter().map(|(s, _, w)| (s, w)).collect()
}

fn sentence_breaks(chars: &[char]) -> Vec<usize> {
    let t = tables();
    let mut out = vec![0];
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\r' && chars.get(i + 1) == Some(&'\n') {
            i += 2;
            out.push(i);
            continue;
        }
        if matches!(c, '\n' | '\r' | '\u{2029}' | '\u{85}') {
            i += 1;
            out.push(i);
            continue;
        }
        if matches!(c, '.' | '?' | '!' | '。' | '！' | '？' | '…') {
            let dot = c == '.';
            let mut j = i + 1;
            while j < chars.len() && matches!(chars[j], '.' | '?' | '!' | '。' | '！' | '？') {
                j += 1;
            }
            while j < chars.len() && matches!(chars[j], ')' | ']' | '"' | '\'' | '»' | '”' | '’' | '}' | '」' | '』') {
                j += 1;
            }
            let mut k = j;
            while k < chars.len() && chars[k].is_whitespace() && !matches!(chars[k], '\n' | '\r' | '\u{2029}') {
                k += 1;
            }
            let numeric = dot && i > 0 && has(&t.number, chars[i - 1]) && chars.get(i + 1).is_some_and(|n| has(&t.number, *n));
            let glued = dot && k == j && k < chars.len() && (has(&t.letter, chars[k]) || has(&t.number, chars[k]));
            let lower = dot && k > j && {
                let mut m = k;
                while m < chars.len() && !chars[m].is_alphabetic() && !matches!(chars[m], '\n' | '\r' | '\u{2029}' | '\u{85}' | '.' | '?' | '!' | '。' | '！' | '？') {
                    m += 1;
                }
                chars.get(m).is_some_and(|n| n.is_lowercase())
            };
            if numeric || glued || lower {
                i = j.max(i + 1);
                continue;
            }
            if k < chars.len() && matches!(chars[k], '\n' | '\r' | '\u{2029}') {
                k += 1;
                if chars[k - 1] == '\r' && chars.get(k) == Some(&'\n') {
                    k += 1;
                }
            }
            if k < chars.len() {
                out.push(k);
            }
            i = k.max(i + 1);
            continue;
        }
        i += 1;
    }
    out
}

pub fn boundaries(granularity: &str, input: &[u16]) -> Vec<(usize, bool)> {
    let text: String = char::decode_utf16(input.iter().copied()).map(|r| r.unwrap_or('\u{fffd}')).collect();
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    let mut units = Vec::with_capacity(chars.len() + 1);
    let mut at = 0;
    for c in &chars {
        units.push(at);
        at += c.len_utf16();
    }
    units.push(at);
    let starts: Vec<(usize, bool)> = match granularity {
        "word" => word_breaks(&chars),
        "sentence" => sentence_breaks(&chars).into_iter().map(|s| (s, false)).collect(),
        _ => grapheme_breaks(&chars).into_iter().map(|s| (s, false)).collect(),
    };
    starts.into_iter().map(|(s, w)| (units[s], w)).collect()
}
