//! `Intl.Collator`: a compact root collation with the orders some languages change.
use std::cell::RefCell;
use std::cmp::Ordering;
use unicode_normalization::char::canonical_combining_class;
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, PartialEq, Default)]
struct Options {
    language: String,
    traditional: bool,
    phonebook: bool,
    strength: u8,
    ignore_punctuation: bool,
    numeric: bool,
    upper_first: bool,
}

impl Options {
    fn parse(text: &str) -> Options {
        let mut o = Options { strength: 3, ..Options::default() };
        for pair in text.split(';') {
            let Some((k, v)) = pair.split_once('=') else { continue };
            match k {
                "loc" => {
                    o.language = v.split('-').next().unwrap_or("").to_string();
                    o.traditional = v.split('-').any(|p| matches!(p, "Hant" | "TW" | "HK" | "MO"));
                }
                "co" => o.phonebook = v == "phonebk",
                "sens" => o.strength = match v { "base" => 1, "accent" => 2, "case" => 4, _ => 3 },
                "ip" => o.ignore_punctuation = v == "true",
                "num" => o.numeric = v == "true",
                "cf" => o.upper_first = v == "upper",
                _ => {}
            }
        }
        o
    }
}

#[derive(Default)]
struct Key {
    primary: Vec<u64>,
    secondary: Vec<u32>,
    tertiary: Vec<u8>,
}

fn tailored(o: &Options, c: char) -> Option<(char, u64)> {
    let table: &[(char, char, u64)] = match o.language.as_str() {
        "sv" | "fi" => &[('å', 'z', 1), ('ä', 'z', 2), ('ö', 'z', 3)],
        "da" | "nb" | "no" | "nn" => &[('æ', 'z', 1), ('ø', 'z', 2), ('å', 'z', 3)],
        "es" => &[('ñ', 'n', 1)],
        "tr" | "az" => &[('ç', 'c', 1), ('ğ', 'g', 1), ('ı', 'h', 1), ('ö', 'o', 1), ('ş', 's', 1), ('ü', 'u', 1)],
        "pl" => &[('ą', 'a', 1), ('ć', 'c', 1), ('ę', 'e', 1), ('ł', 'l', 1), ('ń', 'n', 1), ('ó', 'o', 1), ('ś', 's', 1), ('ź', 'z', 1), ('ż', 'z', 2)],
        "cs" | "sk" => &[('č', 'c', 1), ('ř', 'r', 1), ('š', 's', 1), ('ž', 'z', 1)],
        "zh" => &[('é', 'e', 0), ('e', 'e', 1)],
        "hu" => &[('ö', 'o', 1), ('ü', 'u', 1)],
        "et" => &[('š', 's', 1), ('ž', 's', 2), ('õ', 'w', 1), ('ä', 'w', 2), ('ö', 'w', 3), ('ü', 'w', 4)],
        _ => &[],
    };
    let lower = c.to_lowercase().next().unwrap_or(c);
    table.iter().find(|(from, _, _)| *from == lower).map(|(_, base, n)| (*base, *n))
}

fn bias(o: &Options, c: char) -> u64 {
    let language = o.language.as_str();
    let cp = c as u32;
    let (own, other) = match cp {
        0x0400..=0x052F => (matches!(language, "ru" | "uk" | "bg" | "sr" | "mk" | "be" | "kk"), true),
        0x0600..=0x06FF | 0x0750..=0x077F => (matches!(language, "ar" | "fa" | "ur"), true),
        0x0590..=0x05FF => (language == "he", true),
        0x0370..=0x03FF | 0x1F00..=0x1FFF => (language == "el", true),
        0x0E00..=0x0E7F => (language == "th", true),
        _ => (false, false),
    };
    if own {
        return 12;
    }
    let (hangul, kana, han) = match language {
        "ko" => (12, 18, 14),
        "ja" => (22, 18, 20),
        "zh" => (18, 20, 14),
        _ => (18, 20, 22),
    };
    match cp {
        0xAC00..=0xD7A3 | 0x1100..=0x11FF | 0x3130..=0x318F => hangul,
        0x3041..=0x30FF => kana,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FFFF => han,
        _ if other && language == "ja" => 21,
        _ => 16,
    }
}

thread_local! {
    static HAN: RefCell<std::collections::HashMap<&'static str, std::collections::HashMap<char, u64>>> = RefCell::new(std::collections::HashMap::new());
}

static HAN_DATA: &str = include_str!("data/han.dat");

fn han_rank(o: &Options, c: char) -> Option<u64> {
    let name = match (o.language.as_str(), o.traditional) {
        ("ko", _) => "ko",
        ("zh", false) => "zh",
        ("zh", true) => "zht",
        _ => return None,
    };
    HAN.with(|han| {
        let mut han = han.borrow_mut();
        let table = han.entry(name).or_insert_with(|| {
            let mut chars = std::collections::HashMap::new();
            let mut lines = HAN_DATA.lines();
            while let Some(line) = lines.next() {
                if line.strip_prefix('@') == Some(name) {
                    for (i, ch) in lines.next().unwrap_or("").chars().enumerate() {
                        chars.insert(ch, i as u64 + 1);
                    }
                }
            }
            chars
        });
        Some(table.get(&c).copied().unwrap_or(0x20000 + u64::from(c as u32)))
    })
}

fn root_thorn(c: char) -> Option<(char, u64)> {
    match c.to_lowercase().next() {
        Some('þ') => Some(('z', 4)),
        Some('ı') => Some(('i', 4)),
        _ => None,
    }
}

fn root_expansion(c: char) -> Option<String> {
    let lower = c.to_lowercase().next().unwrap_or(c);
    let text = match (c, lower) {
        ('ẞ', _) => "SS",
        ('ß', _) => "ss",
        (_, 'æ') => "ae",
        (_, 'œ') => "oe",
        (_, 'ø') => "o",
        (_, 'ł') => "l",
        (_, 'đ') => "d",
        (_, 'ħ') => "h",
        (_, 'ŧ') => "t",
        (_, 'ð') => "d",
        _ => return None,
    };
    Some(if c.is_uppercase() { text.to_uppercase() } else { text.to_string() })
}

fn weight_of(o: &Options, c: char, special: Option<(char, u64)>) -> (u64, u64) {
    let g = group(c);
    if g == 3 {
        return (g, u64::from(c.to_digit(10).unwrap_or(c as u32)));
    }
    let lower = c.to_lowercase().next().unwrap_or(c);
    let (base, extra) = special.unwrap_or((lower, 0));
    let (base, extra) = if (0x30A1..=0x30F6).contains(&(base as u32)) { (char::from_u32(base as u32 - 0x60).unwrap_or(base), extra) } else { (base, extra) };
    let b = bias(o, base);
    match han_rank(o, base).filter(|_| matches!(base as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FFFF)) {
        Some(rank) => (g, b << 36 | rank * 8),
        None => (g, b << 36 | (u64::from(base as u32) * 8 + extra)),
    }
}

fn tertiary_of(c: char) -> u8 {
    u8::from(c.is_uppercase() || (0x30A1..=0x30F6).contains(&(c as u32)))
}

fn simple(c: char) -> bool {
    c.is_ascii() || (0xAC00..=0xD7A3).contains(&(c as u32))
}

fn fast(o: &Options, a: &str, b: &str) -> Option<i32> {
    if o.numeric || o.phonebook || o.ignore_punctuation || tailored(o, 'a').is_some() || !a.chars().all(simple) || !b.chars().all(simple) {
        return None;
    }
    if matches!(o.language.as_str(), "sv" | "fi" | "da" | "nb" | "no" | "nn" | "es" | "tr" | "az" | "pl" | "cs" | "sk" | "hu" | "et" | "zh") {
        return None;
    }
    let key = |c: char| {
        let (g, w) = weight_of(o, c, None);
        g << 40 | w
    };
    let (mut x, mut y) = (a.chars(), b.chars());
    loop {
        match (x.next(), y.next()) {
            (Some(p), Some(q)) => {
                let (kp, kq) = (key(p), key(q));
                if kp != kq {
                    return Some(if kp < kq { -1 } else { 1 });
                }
            }
            (None, Some(_)) => return Some(-1),
            (Some(_), None) => return Some(1),
            (None, None) => break,
        }
    }
    if o.strength == 3 || o.strength == 4 {
        for (p, q) in a.chars().zip(b.chars()) {
            let (tp, tq) = (tertiary_of(p), tertiary_of(q));
            if tp != tq {
                let order = if tp < tq { -1 } else { 1 };
                return Some(if o.upper_first { -order } else { order });
            }
        }
    }
    Some(0)
}

fn group(c: char) -> u64 {
    if c.is_whitespace() {
        0
    } else if c.is_alphabetic() {
        4
    } else if c.is_numeric() {
        3
    } else if "`^¨¸´˜$+<=>|~¤¢£¥¦§©¬®°±¶×÷".contains(c) || ('\u{2190}'..='\u{2bff}').contains(&c) || ('\u{20a0}'..='\u{20cf}').contains(&c) {
        2
    } else {
        1
    }
}

fn build(o: &Options, text: &str) -> Key {
    let mut key = Key::default();
    let mut source: Vec<(char, Option<(char, u64)>, u32)> = Vec::new();
    for ch in text.nfc() {
        if o.phonebook && o.language == "de" {
            let upper = ch.is_uppercase();
            let fix = |a: char, b: char| if upper { [a.to_ascii_uppercase(), b.to_ascii_uppercase()] } else { [a, b] };
            let expanded = match ch.to_lowercase().next() {
                Some('ä') => Some(fix('a', 'e')),
                Some('ö') => Some(fix('o', 'e')),
                Some('ü') => Some(fix('u', 'e')),
                _ => None,
            };
            if let Some(pair) = expanded {
                source.extend(pair.iter().map(|c| (*c, None, 0)));
                continue;
            }
        }
        if let Some(t) = tailored(o, ch).or_else(|| root_thorn(ch)) {
            source.push((ch, Some(t), 0));
        } else if let Some(expanded) = root_expansion(ch) {
            source.extend(expanded.chars().enumerate().map(|(i, c)| (c, None, u32::from(i == 0))));
        } else if (0xAC00..=0xD7A3).contains(&(ch as u32)) {
            source.push((ch, None, 0));
        } else {
            source.extend(std::iter::once(ch).nfd().map(|c| (c, None, 0)));
        }
    }
    let mut i = 0;
    while i < source.len() {
        let (c, special, mark) = source[i];
        if canonical_combining_class(c) != 0 {
            if let Some(last) = key.secondary.last_mut() {
                *last = last.wrapping_mul(31).wrapping_add(c as u32);
            }
            i += 1;
            continue;
        }
        let g = group(c);
        if o.ignore_punctuation && g <= 1 {
            i += 1;
            continue;
        }
        if o.numeric && c.is_ascii_digit() {
            let mut j = i;
            while j < source.len() && source[j].0.is_ascii_digit() {
                j += 1;
            }
            let digits: String = source[i..j].iter().map(|x| x.0).collect::<String>().trim_start_matches('0').to_string();
            key.primary.push(3 << 40 | (digits.len() as u64) << 8);
            key.secondary.push(0);
            key.tertiary.push(0);
            for d in digits.chars() {
                key.primary.push(3 << 40 | 1 << 39 | u64::from(d.to_digit(10).unwrap_or(0)));
                key.secondary.push(0);
                key.tertiary.push(0);
            }
            i = j;
            continue;
        }
        let (g, weight) = weight_of(o, c, special);
        key.primary.push(g << 40 | weight);
        key.secondary.push(mark);
        key.tertiary.push(tertiary_of(c));
        i += 1;
    }
    key
}

thread_local! {
    static LAST: RefCell<(String, std::rc::Rc<Options>)> = RefCell::new((String::new(), std::rc::Rc::new(Options::default())));
}

pub fn compare(config: &str, a: &str, b: &str) -> i32 {
    let o = LAST.with(|last| {
        let mut last = last.borrow_mut();
        if last.0 != config {
            *last = (config.to_string(), std::rc::Rc::new(Options::parse(config)));
        }
        last.1.clone()
    });
    if a == b {
        return 0;
    }
    if let Some(order) = fast(&o, a, b) {
        return order;
    }
    let (ka, kb) = (build(&o, a), build(&o, b));
    let mut order = ka.primary.cmp(&kb.primary);
    if order == Ordering::Equal && (o.strength == 2 || o.strength == 3) {
        order = ka.secondary.cmp(&kb.secondary);
    }
    if order == Ordering::Equal && (o.strength == 3 || o.strength == 4) {
        order = ka.tertiary.cmp(&kb.tertiary);
        if o.upper_first {
            order = order.reverse();
        }
    }
    match order {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_accents_after_letters_and_lower_before_upper() {
        assert_eq!(compare("loc=en;sens=variant", "a", "á"), -1);
        assert_eq!(compare("loc=en;sens=variant", "a", "A"), -1);
        assert_eq!(compare("loc=en;sens=variant", "b", "á"), 1);
        assert_eq!(compare("loc=en;sens=base", "a", "Á"), 0);
    }

    #[test]
    fn expansions_equal_their_letters_below_accent_strength() {
        for (a, b) in [("ß", "ss"), ("æ", "ae"), ("œ", "oe"), ("Æ", "AE")] {
            assert_eq!(compare("loc=en;sens=base", a, b), 0);
            assert_eq!(compare("loc=en;sens=case", &a.to_lowercase(), &b.to_lowercase()), 0);
            assert_eq!(compare("loc=en;sens=accent", a, b), 1);
            assert_eq!(compare("loc=en;sens=variant", b, a), -1);
        }
        assert_eq!(compare("loc=en", "ß", "st"), -1);
        assert_eq!(compare("loc=en", "þ", "zz"), 1);
    }

    #[test]
    fn own_script_sorts_first() {
        assert_eq!(compare("loc=ru", "б", "a"), -1);
        assert_eq!(compare("loc=en", "б", "a"), 1);
        assert_eq!(compare("loc=ko", "가", "a"), -1);
    }

    #[test]
    fn sorts_digit_runs_by_value() {
        assert_eq!(compare("loc=en;num=true", "a10", "a9"), 1);
        assert_eq!(compare("loc=en", "a10", "a9"), -1);
    }
}
