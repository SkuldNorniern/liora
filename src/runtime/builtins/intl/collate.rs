//! `Intl.Collator`: a compact root collation with the orders some languages change.
use std::cell::RefCell;
use std::cmp::Ordering;
use unicode_normalization::char::canonical_combining_class;
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, PartialEq, Default)]
struct Options {
    language: String,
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
                "loc" => o.language = v.split('-').next().unwrap_or("").to_string(),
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
        "hu" => &[('ö', 'o', 1), ('ü', 'u', 1)],
        "et" => &[('š', 's', 1), ('ž', 's', 2), ('õ', 'w', 1), ('ä', 'w', 2), ('ö', 'w', 3), ('ü', 'w', 4)],
        _ => &[],
    };
    let lower = c.to_lowercase().next().unwrap_or(c);
    table.iter().find(|(from, _, _)| *from == lower).map(|(_, base, n)| (*base, *n))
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
    let mut source: Vec<(char, Option<(char, u64)>)> = Vec::new();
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
                source.extend(pair.iter().map(|c| (*c, None)));
                continue;
            }
        }
        if let Some(t) = tailored(o, ch) {
            source.push((ch, Some(t)));
        } else {
            source.extend(std::iter::once(ch).nfd().map(|c| (c, None)));
        }
    }
    let mut i = 0;
    while i < source.len() {
        let (c, special) = source[i];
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
        let lower = c.to_lowercase().next().unwrap_or(c);
        let (base, extra) = special.unwrap_or((lower, 0));
        let weight = if g == 3 { u64::from(c.to_digit(10).unwrap_or(c as u32)) } else { u64::from(base as u32) * 8 + extra };
        key.primary.push(g << 40 | weight);
        key.secondary.push(0);
        key.tertiary.push(u8::from(c.is_uppercase()));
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
    fn sorts_digit_runs_by_value() {
        assert_eq!(compare("loc=en;num=true", "a10", "a9"), 1);
        assert_eq!(compare("loc=en", "a10", "a9"), -1);
    }
}
