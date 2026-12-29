//! `Intl.DisplayNames`: the names of languages, regions, scripts, currencies, calendars and fields.
use super::data::File;
use super::plural::NUMBERS;

static NAMES: File = File::new(include_str!("data/names.dat"));

fn lookup(locale: &str, key: &str) -> Option<&'static str> {
    let section = NAMES.section("names");
    let mut tag = locale.to_string();
    for _ in 0..6 {
        if let Some(v) = section.get(&format!("{tag}/{key}")) {
            return Some(v);
        }
        tag = NUMBERS.section("nparent").get(&tag)?.to_string();
    }
    None
}

fn dialect_name(locale: &str, code: &str) -> Option<&'static str> {
    let section = NAMES.section("names");
    let mut tag = locale.to_string();
    for _ in 0..6 {
        if let Some(v) = section.get(&format!("{tag}/D.{code}")) {
            return Some(v);
        }
        if section.get(&format!("{tag}/L.en")).is_some() {
            return None;
        }
        tag = NUMBERS.section("nparent").get(&tag)?.to_string();
    }
    None
}

fn name(locale: &str, kind: &str, code: &str, style: &str) -> Option<String> {
    let initial = &style[..1];
    let kind = match kind {
        "language" => 'L',
        "region" => 'R',
        "script" => 'S',
        "currency" => 'C',
        "calendar" => 'K',
        _ => 'F',
    };
    if initial != "l" {
        if let Some(v) = lookup(locale, &format!("{kind}.{code}.{initial}")) {
            return Some(v.to_string());
        }
    }
    lookup(locale, &format!("{kind}.{code}")).map(str::to_string)
}

fn language(locale: &str, code: &str, style: &str, dialect: bool) -> Option<String> {
    if dialect {
        if let Some(v) = dialect_name(locale, code) {
            return Some(v.to_string());
        }
    }
    let mut parts = code.split('-');
    let lang = parts.next()?;
    let base = name(locale, "language", lang, style)?;
    let mut qualifiers: Vec<String> = Vec::new();
    for part in parts {
        let found = if part.len() == 4 && part.chars().all(|c| c.is_ascii_alphabetic()) {
            name(locale, "script", part, style)
        } else if part.len() == 2 || part.len() == 3 && part.chars().all(|c| c.is_ascii_digit()) {
            name(locale, "region", part, style)
        } else {
            None
        };
        qualifiers.push(found.unwrap_or_else(|| part.to_string()));
    }
    if qualifiers.is_empty() {
        return Some(base);
    }
    let pattern = lookup(locale, "P.p").unwrap_or(" ({0})");
    let separator = lookup(locale, "P.s").unwrap_or(", ");
    Some(format!("{base}{}", pattern.replace("{0}", &qualifiers.join(separator))))
}

pub fn display(locale: &str, kind: &str, code: &str, style: &str, dialect: bool) -> Option<String> {
    let style = if style.is_empty() { "long" } else { style };
    match kind {
        "language" => language(locale, code, style, dialect),
        "region" | "script" | "currency" | "calendar" => name(locale, kind, code, style),
        "dateTimeField" => name(locale, "dateTimeField", code, style),
        _ => None,
    }
}
