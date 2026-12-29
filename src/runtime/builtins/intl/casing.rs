//! `toLocaleLowerCase` and `toLocaleUpperCase`: the language-sensitive mappings of SpecialCasing.
use crate::runtime::regex::data::property;
use crate::runtime::regex::set::Ranges;
use std::sync::OnceLock;
use unicode_normalization::char::canonical_combining_class;

fn soft_dotted(c: char) -> bool {
    static SET: OnceLock<Ranges> = OnceLock::new();
    let set = SET.get_or_init(|| property("Soft_Dotted", None).unwrap_or_default());
    let c = c as u32;
    set.iter().any(|&(lo, hi)| c >= lo && c <= hi)
}

fn more_above(rest: &[char]) -> bool {
    for &c in rest {
        match canonical_combining_class(c) {
            230 => return true,
            0 => return false,
            _ => {}
        }
    }
    false
}

fn dot_above_follows(rest: &[char]) -> Option<usize> {
    for (i, &c) in rest.iter().enumerate() {
        if c == '\u{307}' {
            return Some(i);
        }
        if matches!(canonical_combining_class(c), 0 | 230) {
            return None;
        }
    }
    None
}

pub fn convert(language: &str, text: &str, upper: bool) -> Option<String> {
    let turkic = matches!(language, "tr" | "az");
    let lithuanian = language == "lt";
    if !turkic && !lithuanian {
        return None;
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut skip: Vec<usize> = Vec::new();
    for (i, &c) in chars.iter().enumerate() {
        if skip.contains(&i) {
            continue;
        }
        let rest = &chars[i + 1..];
        if upper {
            if turkic && c == 'i' {
                out.push('İ');
                continue;
            }
            if lithuanian && c == '\u{307}' {
                let mut j = i;
                let mut after_soft = false;
                while j > 0 {
                    j -= 1;
                    if soft_dotted(chars[j]) {
                        after_soft = true;
                        break;
                    }
                    if matches!(canonical_combining_class(chars[j]), 0 | 230) {
                        break;
                    }
                }
                if after_soft {
                    continue;
                }
            }
            out.extend(c.to_uppercase());
            continue;
        }
        if turkic {
            match c {
                'İ' => {
                    out.push('i');
                    continue;
                }
                'I' => {
                    if let Some(at) = dot_above_follows(rest) {
                        skip.push(i + 1 + at);
                        out.push('i');
                    } else {
                        out.push('ı');
                    }
                    continue;
                }
                _ => {}
            }
        }
        if lithuanian {
            match c {
                'I' | 'J' | 'Į' if more_above(rest) => {
                    out.extend(c.to_lowercase());
                    out.push('\u{307}');
                    continue;
                }
                'Ì' => {
                    out.push_str("i\u{307}\u{300}");
                    continue;
                }
                'Í' => {
                    out.push_str("i\u{307}\u{301}");
                    continue;
                }
                'Ĩ' => {
                    out.push_str("i\u{307}\u{303}");
                    continue;
                }
                _ => {}
            }
        }
        out.extend(c.to_lowercase());
    }
    Some(out)
}
