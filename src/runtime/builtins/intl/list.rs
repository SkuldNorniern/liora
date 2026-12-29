//! `Intl.ListFormat` and `Intl.RelativeTimeFormat`: pattern data of a language to parts.
use super::data::File;
use super::decimal::Value;
use super::numfmt::{self, Config, Part};
use super::plural::NUMBERS;

pub static MISC: File = File::new(include_str!("data/misc.dat"));

pub fn lookup(kind: &str, locale: &str, key: &str) -> Option<&'static str> {
    let section = MISC.section(kind);
    let mut tag = locale.to_string();
    for _ in 0..6 {
        if let Some(v) = section.get(&format!("{tag}/{key}")) {
            return Some(v);
        }
        tag = NUMBERS.section("nparent").get(&tag)?.to_string();
    }
    None
}

fn literal(value: impl Into<String>) -> Part {
    Part { kind: "literal", value: value.into(), source: 0 }
}

fn spanish_conjunction(next: &str) -> bool {
    let lower: Vec<char> = next.chars().take(3).flat_map(char::to_lowercase).collect();
    let rest = if lower.first() == Some(&'h') { &lower[1..] } else { &lower[..] };
    rest.first() == Some(&'i') && !matches!(rest.get(1), Some('a' | 'e' | 'o' | 'u'))
}

fn spanish_disjunction(next: &str) -> bool {
    let lower = next.to_lowercase();
    lower.starts_with('o') || lower.starts_with("ho") || lower.starts_with('8') || lower.starts_with("11")
}

fn hebrew(next: &str) -> bool {
    next.chars().next().is_some_and(|c| ('\u{590}'..='\u{5ff}').contains(&c))
}

fn adjust(language: &str, glue: &str, next: &str) -> String {
    match (language, glue) {
        ("es", " y ") if spanish_conjunction(next) => " e ".into(),
        ("es", " o ") if spanish_disjunction(next) => " u ".into(),
        ("he", g) if g.ends_with("ו-") && hebrew(next) => g.trim_end_matches('-').into(),
        _ => glue.into(),
    }
}

pub fn list_parts(locale: &str, kind: &str, style: &str, items: &[String]) -> Vec<Part> {
    let mut out = Vec::new();
    let element = |s: &String| Part { kind: "element", value: s.clone(), source: 0 };
    match items.len() {
        0 => return out,
        1 => return vec![element(&items[0])],
        _ => {}
    }
    let row = lookup("lf", locale, &format!("{kind}.{style}")).unwrap_or(" \u{1f}, \u{1f}, \u{1f}, ");
    let glue: Vec<&str> = row.split('\u{1f}').collect();
    let language = locale.split('-').next().unwrap_or("en");
    let at = |i: usize| glue.get(i).copied().unwrap_or(", ");
    let last = items.len() - 1;
    for (i, item) in items.iter().enumerate() {
        out.push(element(item));
        if i == last {
            break;
        }
        let g = if items.len() == 2 {
            at(0)
        } else if i == 0 {
            at(1)
        } else if i == last - 1 {
            at(3)
        } else {
            at(2)
        };
        let g = if i == last - 1 { adjust(language, g, &items[last]) } else { g.to_string() };
        if !g.is_empty() {
            out.push(literal(g));
        }
    }
    out
}

pub fn relative_parts(cfg: &Config, style: &str, unit: &str, value: &str, auto: &str) -> Vec<Part> {
    let locale = cfg.locale.as_str();
    let tag = &style[..1];
    if !auto.is_empty() {
        if let Some(text) = lookup("rt", locale, &format!("{tag}.{unit}.a{auto}")).filter(|t| !t.is_empty()) {
            return vec![literal(text)];
        }
    }
    let negative = value.starts_with('-');
    let magnitude = Value::parse(value.trim_start_matches('-'));
    let category = numfmt::select(cfg, &magnitude, false);
    let direction = if negative { "p" } else { "f" };
    let template = lookup("rt", locale, &format!("{tag}.{unit}.{direction}.{category}"))
        .or_else(|| lookup("rt", locale, &format!("{tag}.{unit}.{direction}.other")))
        .unwrap_or("\u{1}");
    let mut out = Vec::new();
    for (i, piece) in template.split('\u{1}').enumerate() {
        if i > 0 {
            out.extend(numfmt::format_to_parts(cfg, &magnitude));
        }
        if !piece.is_empty() {
            out.push(literal(piece));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn text(parts: &[Part]) -> String {
        parts.iter().map(|p| p.value.as_str()).collect()
    }

    #[test]
    fn english_conjunction_has_serial_comma() {
        assert_eq!(text(&list_parts("en", "conjunction", "long", &items(&["A", "B", "C"]))), "A, B, and C");
        assert_eq!(text(&list_parts("en", "conjunction", "long", &items(&["A", "B"]))), "A and B");
    }

    #[test]
    fn spanish_changes_conjunction_before_i() {
        assert_eq!(text(&list_parts("es", "conjunction", "long", &items(&["A", "ido"]))), "A e ido");
        assert_eq!(text(&list_parts("es", "conjunction", "long", &items(&["A", "hie"]))), "A y hie");
        assert_eq!(text(&list_parts("es", "disjunction", "long", &items(&["A", "8"]))), "A u 8");
    }

    #[test]
    fn korean_relative_day() {
        let cfg = Config::parse("loc=ko;nu=latn");
        assert_eq!(text(&relative_parts(&cfg, "long", "day", "-3", "")), "3일 전");
        assert_eq!(text(&relative_parts(&cfg, "long", "day", "-1", "-1")), "어제");
    }
}
