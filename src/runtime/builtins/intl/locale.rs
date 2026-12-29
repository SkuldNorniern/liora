//! `Intl.Locale`: building a tag from a tag and options, and what it says about itself.
use super::likely::{maximize_id, minimize_id};
use super::tag::{is_valid_language, is_valid_region, is_valid_script, is_valid_variant, Tag, LOCALE};

pub fn canonical(text: &str) -> Option<String> {
    let mut tag = Tag::parse(text)?;
    tag.canonicalize();
    Some(tag.to_string())
}

pub struct Overrides<'a> {
    pub language: Option<&'a str>,
    pub script: Option<&'a str>,
    pub region: Option<&'a str>,
    pub variants: Option<&'a str>,
    pub keywords: [(&'static str, Option<&'a str>); 7],
}

pub const KEYS: [&str; 7] = ["ca", "co", "fw", "hc", "kf", "kn", "nu"];

pub fn construct(tag: &str, with: &Overrides) -> Option<String> {
    let mut tag = Tag::parse(tag)?;
    tag.canonicalize();
    if let Some(language) = with.language {
        if !is_valid_language(language) {
            return None;
        }
        tag.id.language = language.to_ascii_lowercase();
    }
    if let Some(script) = with.script {
        if !is_valid_script(script) {
            return None;
        }
        tag.id.script = Some(script.to_string());
    }
    if let Some(region) = with.region {
        if !is_valid_region(region) {
            return None;
        }
        tag.id.region = Some(region.to_ascii_uppercase());
    }
    if let Some(variants) = with.variants {
        let list: Vec<String> = variants.split('-').map(|v| v.to_ascii_lowercase()).collect();
        if list.iter().any(|v| !is_valid_variant(v)) {
            return None;
        }
        let mut sorted = list.clone();
        sorted.sort();
        sorted.dedup();
        if sorted.len() != list.len() {
            return None;
        }
        tag.id.variants = list;
    }
    if with.language.is_some() || with.script.is_some() || with.region.is_some() || with.variants.is_some() {
        let text = tag.to_string();
        let mut again = Tag::parse(&text)?;
        again.canonicalize();
        tag = again;
    }
    for (key, value) in &with.keywords {
        if let Some(v) = value {
            tag.set_keyword(key, Some(&v.to_ascii_lowercase()));
        }
    }
    tag.canonicalize();
    Some(tag.to_string())
}

pub fn part(tag: &str, name: &str) -> Option<String> {
    let tag = Tag::parse(tag)?;
    match name {
        "language" => Some(tag.id.language.clone()),
        "script" => tag.id.script.clone(),
        "region" => tag.id.region.clone(),
        "variants" => (!tag.id.variants.is_empty()).then(|| tag.id.variants.join("-")),
        "baseName" => Some(tag.base_name()),
        "calendar" => tag.keyword("ca").map(String::from),
        "collation" => tag.keyword("co").map(String::from),
        "hourCycle" => tag.keyword("hc").map(String::from),
        "caseFirst" => tag.keyword("kf").map(String::from),
        "numeric" => tag.keyword("kn").map(|v| (v.is_empty() || v == "true").to_string()),
        "numberingSystem" => tag.keyword("nu").map(String::from),
        "firstDayOfWeek" => tag.keyword("fw").map(String::from),
        _ => None,
    }
}

pub fn maximize(tag: &str) -> Option<String> {
    let mut tag = Tag::parse(tag)?;
    tag.id = maximize_id(&tag.id);
    Some(tag.to_string())
}

pub fn minimize(tag: &str) -> Option<String> {
    let mut tag = Tag::parse(tag)?;
    tag.id = minimize_id(&tag.id);
    Some(tag.to_string())
}

fn subdivision_region(value: &str) -> Option<String> {
    let region = value.get(..2)?;
    (value.len() >= 3 && region.bytes().all(|b| b.is_ascii_alphabetic())).then(|| region.to_ascii_uppercase())
}

fn region_override(value: &str) -> Option<String> {
    let region = value.get(..2)?;
    (value.len() == 6 && value.ends_with("zzzz") && region.bytes().all(|b| b.is_ascii_alphabetic())).then(|| region.to_ascii_uppercase())
}

fn regions(tag: &Tag) -> (String, Option<String>) {
    let region = tag
        .id
        .region
        .clone()
        .or_else(|| tag.keyword("sd").and_then(subdivision_region))
        .or_else(|| maximize_id(&tag.id).region)
        .unwrap_or_else(|| "001".to_string());
    (region, tag.keyword("rg").and_then(region_override))
}

fn regional(name: &str, region: &str) -> Option<&'static str> {
    let data = LOCALE.section(name);
    data.get(region).or_else(|| (region == "001").then(|| data.get("*")).flatten()).or_else(|| data.get("*"))
}

fn known_region(region: &str) -> bool {
    region == "001" || LOCALE.section("likely").get(&format!("--{region}")).is_some() || LOCALE.section("rtz").get(region).is_some()
}

fn pick_region(tag: &Tag) -> String {
    let (region, over) = regions(tag);
    match over {
        Some(o) if known_region(&o) => o,
        _ => region,
    }
}

pub fn info(tag: &str, what: &str) -> Option<String> {
    let tag = Tag::parse(tag)?;
    match what {
        "calendars" => {
            if let Some(c) = tag.keyword("ca").filter(|c| !c.is_empty()) {
                return Some(c.to_string());
            }
            Some(regional("rcal", &pick_region(&tag))?.to_string())
        }
        "hourCycles" => {
            if let Some(h) = tag.keyword("hc").filter(|c| !c.is_empty()) {
                return Some(h.to_string());
            }
            let region = pick_region(&tag);
            if let Some(own) = LOCALE.section("lrhc").get(&format!("{}-{region}", tag.id.language)) {
                return Some(own.to_string());
            }
            Some(regional("rhc", &region)?.to_string())
        }
        "collations" => {
            if let Some(c) = tag.keyword("co").filter(|c| !c.is_empty()) {
                return Some(c.to_string());
            }
            let data = LOCALE.section("lcol");
            Some(data.get(&tag.id.language).or_else(|| data.get("*"))?.to_string())
        }
        "numberingSystems" => {
            if let Some(n) = tag.keyword("nu").filter(|c| !c.is_empty()) {
                return Some(n.to_string());
            }
            let data = LOCALE.section("lnu");
            let region = tag.id.region.clone().or_else(|| maximize_id(&tag.id).region).unwrap_or_default();
            Some(data.get(&format!("{}-{region}", tag.id.language)).or_else(|| data.get(&tag.id.language)).unwrap_or("latn").to_string())
        }
        "timeZones" => {
            let region = tag.id.region.clone()?;
            Some(LOCALE.section("rtz").get(&region).unwrap_or("").to_string())
        }
        "direction" => {
            let max = maximize_id(&tag.id);
            let rtl = LOCALE.section("rtl").get("scripts").unwrap_or("");
            let script = max.script.as_deref();
            let known = script.is_some_and(|s| s == "Latn" || rtl.split(',').any(|x| x == s) || LOCALE.section("likely").get(&format!("-{s}")).is_some());
            if known {
                return Some(if rtl.split(',').any(|x| Some(x) == script) { "rtl" } else { "ltr" }.to_string());
            }
            if LOCALE.section("ldir").get(&tag.id.language).is_some() {
                return Some("rtl".to_string());
            }
            Some(String::new())
        }
        "week" => {
            let region = pick_region(&tag);
            let row = regional("rweek", &region)?;
            let mut it = row.split(';');
            let first = it.next()?;
            let minimal = it.next()?;
            let weekend = it.next()?;
            let first = match tag.keyword("fw") {
                Some("mon") => "1",
                Some("tue") => "2",
                Some("wed") => "3",
                Some("thu") => "4",
                Some("fri") => "5",
                Some("sat") => "6",
                Some("sun") => "7",
                _ => first,
            };
            Some(format!("{first};{minimal};{weekend}"))
        }
        _ => None,
    }
}

pub fn available(tag: &str) -> bool {
    let (language, rest) = match tag.split_once('-') {
        Some((l, r)) => (l, r),
        None => (tag, ""),
    };
    LOCALE.section("avail").get(language).is_some_and(|list| list.split(',').any(|entry| entry == rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_replace_parts_and_keywords() {
        let with = Overrides { language: None, script: None, region: Some("kr"), variants: None, keywords: [("ca", Some("Gregory")), ("co", None), ("fw", None), ("hc", None), ("kf", None), ("kn", None), ("nu", Some("latn"))] };
        assert_eq!(construct("ko-u-ca-buddhist", &with).as_deref(), Some("ko-KR-u-ca-gregory-nu-latn"));
    }

    #[test]
    fn reads_keywords() {
        assert_eq!(part("en-u-kn-true", "numeric").as_deref(), Some("true"));
        assert_eq!(part("en", "numeric"), None);
        assert_eq!(part("en-u-hc-h23", "hourCycle").as_deref(), Some("h23"));
    }
}
