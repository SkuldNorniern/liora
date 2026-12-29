//! Likely subtags: filling a language identifier out and cutting it down again.
use super::tag::{LangId, LOCALE};

fn split(value: &str) -> (&str, &str, &str) {
    let mut it = value.splitn(3, '-');
    (it.next().unwrap_or(""), it.next().unwrap_or(""), it.next().unwrap_or(""))
}

fn some(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_string())
}

pub fn maximize_id(id: &LangId) -> LangId {
    let likely = LOCALE.section("likely");
    let mut out = id.clone();
    let und = id.language == "und";
    if !und && id.script.is_some() && id.region.is_some() {
        return out;
    }
    let from_language = likely.get(&id.language);
    if !und && from_language.is_none() {
        return out;
    }
    if !und {
        let (l, s, r) = split(from_language.unwrap_or(""));
        if !l.is_empty() {
            out.language = l.to_string();
        }
        match (&id.script, &id.region) {
            (None, None) => {
                out.script = some(s);
                out.region = some(r);
            }
            (Some(script), None) => {
                let exact = LOCALE.section("likelyls").get(&format!("{}-{script}", id.language));
                let via_script = likely.get(&format!("-{script}")).map(|v| split(v).1.to_string());
                out.region = exact.map(String::from).or_else(|| if s == script { some(r) } else { via_script.and_then(|v| some(&v)) }).or_else(|| some(r));
            }
            (None, Some(region)) => {
                out.script = LOCALE.section("likelylr").get(&format!("{}-{region}", id.language)).map(String::from).or_else(|| some(s));
            }
            _ => {}
        }
        return out;
    }
    let by_region = id.region.as_ref().and_then(|r| likely.get(&format!("--{r}")));
    let by_script = id.script.as_ref().and_then(|s| likely.get(&format!("-{s}")));
    let (language, script, region) = match (&id.script, &id.region) {
        (None, None) => {
            let (l, s, r) = split(likely.get("und").unwrap_or("en-Latn-US"));
            (l.to_string(), some(s), some(r))
        }
        (Some(_), None) => {
            let (l, r) = by_script.map(|v| v.split_once('-').unwrap_or((v, ""))).unwrap_or(("en", "US"));
            (l.to_string(), id.script.clone(), some(r))
        }
        (None, Some(_)) => {
            let (l, s) = by_region.map(|v| v.split_once('-').unwrap_or((v, ""))).unwrap_or(("en", "Latn"));
            (l.to_string(), some(s), id.region.clone())
        }
        (Some(script), Some(_)) => {
            let region_hit = by_region.map(|v| v.split_once('-').unwrap_or((v, ""))).filter(|(_, s)| s == script);
            let language = region_hit.map(|(l, _)| l).or_else(|| by_script.map(|v| v.split_once('-').unwrap_or((v, "")).0)).unwrap_or("en");
            (language.to_string(), id.script.clone(), id.region.clone())
        }
    };
    out.language = language;
    out.script = script;
    out.region = region;
    out
}

pub fn minimize_id(id: &LangId) -> LangId {
    let max = maximize_id(&LangId { variants: Vec::new(), ..id.clone() });
    let rebuilt = |script: Option<&String>, region: Option<&String>| LangId { language: max.language.clone(), script: script.cloned(), region: region.cloned(), variants: Vec::new() };
    let mut out = [rebuilt(None, None), rebuilt(None, max.region.as_ref()), rebuilt(max.script.as_ref(), None)]
        .into_iter()
        .find(|trial| maximize_id(trial) == max)
        .unwrap_or(max);
    out.variants = id.variants.clone();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::builtins::intl::tag::Tag;

    fn id(text: &str) -> LangId {
        Tag::parse(text).unwrap().id
    }

    #[test]
    fn fills_and_cuts() {
        assert_eq!(maximize_id(&id("ko")).to_string(), "ko-Kore-KR");
        assert_eq!(maximize_id(&id("und")).to_string(), "en-Latn-US");
        assert_eq!(maximize_id(&id("zh-TW")).to_string(), "zh-Hant-TW");
        assert_eq!(maximize_id(&id("und-JP")).to_string(), "ja-Jpan-JP");
        assert_eq!(minimize_id(&id("ko-Kore-KR")).to_string(), "ko");
        assert_eq!(minimize_id(&id("zh-Hant-TW")).to_string(), "zh-TW");
        assert_eq!(minimize_id(&id("und")).to_string(), "en");
    }
}
