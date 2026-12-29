//! Unicode locale identifiers: structure, canonical form.
use super::data::File;

pub static LOCALE: File = File::new(include_str!("data/locale.dat"));

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LangId {
    pub language: String,
    pub script: Option<String>,
    pub region: Option<String>,
    pub variants: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tag {
    pub id: LangId,
    pub attributes: Vec<String>,
    pub keywords: Vec<(String, String)>,
    pub has_unicode: bool,
    pub transform_lang: Option<LangId>,
    pub transform_fields: Vec<(String, String)>,
    pub has_transform: bool,
    pub other: Vec<(char, String)>,
    pub private: Option<String>,
}

fn alpha(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphabetic())
}

fn alnum(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn is_language(s: &str) -> bool {
    alpha(s) && matches!(s.len(), 2 | 3 | 5..=8)
}

fn is_script(s: &str) -> bool {
    s.len() == 4 && alpha(s)
}

fn is_region(s: &str) -> bool {
    (s.len() == 2 && alpha(s)) || (s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit()))
}

fn is_variant(s: &str) -> bool {
    (5..=8).contains(&s.len()) && alnum(s) || (s.len() == 4 && s.as_bytes()[0].is_ascii_digit() && alnum(s))
}

fn title(s: &str) -> String {
    let mut out = s[..1].to_ascii_uppercase();
    out.push_str(&s[1..].to_ascii_lowercase());
    out
}

pub fn is_valid_language(s: &str) -> bool {
    is_language(s)
}

pub fn is_valid_script(s: &str) -> bool {
    is_script(s)
}

pub fn is_valid_region(s: &str) -> bool {
    is_region(s)
}

pub fn is_valid_variant(s: &str) -> bool {
    is_variant(s)
}

fn parse_id(parts: &[&str], at: &mut usize, transform: bool) -> Option<LangId> {
    let language = parts.get(*at).filter(|p| is_language(p))?;
    let mut id = LangId { language: language.to_ascii_lowercase(), ..LangId::default() };
    *at += 1;
    if let Some(p) = parts.get(*at).filter(|p| is_script(p)) {
        id.script = Some(title(p));
        *at += 1;
    }
    if let Some(p) = parts.get(*at).filter(|p| is_region(p)) {
        id.region = Some(p.to_ascii_uppercase());
        *at += 1;
    }
    while let Some(p) = parts.get(*at).filter(|p| is_variant(p)) {
        let v = p.to_ascii_lowercase();
        if id.variants.contains(&v) {
            return None;
        }
        id.variants.push(v);
        *at += 1;
    }
    let _ = transform;
    Some(id)
}

impl Tag {
    pub fn parse(text: &str) -> Option<Tag> {
        if !text.is_ascii() || text.is_empty() {
            return None;
        }
        let parts: Vec<&str> = text.split('-').collect();
        if parts.iter().any(|p| p.is_empty() || p.len() > 8 || !alnum(p)) {
            return None;
        }
        let mut at = 0;
        let mut tag = Tag { id: parse_id(&parts, &mut at, false)?, ..Tag::default() };
        let mut seen = String::new();
        while at < parts.len() {
            let singleton = parts[at];
            if singleton.len() != 1 {
                return None;
            }
            let c = singleton.as_bytes()[0].to_ascii_lowercase() as char;
            if seen.contains(c) {
                return None;
            }
            seen.push(c);
            at += 1;
            let start = at;
            match c {
                'x' => {
                    if at >= parts.len() {
                        return None;
                    }
                    tag.private = Some(parts[at..].join("-").to_ascii_lowercase());
                    at = parts.len();
                }
                'u' => {
                    tag.has_unicode = true;
                    while let Some(p) = parts.get(at).filter(|p| (3..=8).contains(&p.len())) {
                        let a = p.to_ascii_lowercase();
                        if !tag.attributes.contains(&a) {
                            tag.attributes.push(a);
                        }
                        at += 1;
                    }
                    while let Some(key) = parts.get(at).filter(|p| p.len() == 2) {
                        let b = key.as_bytes();
                        if !b[1].is_ascii_alphabetic() {
                            return None;
                        }
                        at += 1;
                        let mut value = Vec::new();
                        while let Some(p) = parts.get(at).filter(|p| (3..=8).contains(&p.len())) {
                            value.push(p.to_ascii_lowercase());
                            at += 1;
                        }
                        let key = key.to_ascii_lowercase();
                        if !tag.keywords.iter().any(|(k, _)| *k == key) {
                            tag.keywords.push((key, value.join("-")));
                        }
                    }
                    if at == start {
                        return None;
                    }
                }
                't' => {
                    tag.has_transform = true;
                    if let Some(p) = parts.get(at) {
                        if is_language(p) {
                            tag.transform_lang = Some(parse_id(&parts, &mut at, true)?);
                        }
                    }
                    while let Some(key) = parts.get(at).filter(|p| p.len() == 2) {
                        let b = key.as_bytes();
                        if !(b[0].is_ascii_alphabetic() && b[1].is_ascii_digit()) {
                            return None;
                        }
                        at += 1;
                        let mut value = Vec::new();
                        while let Some(p) = parts.get(at).filter(|p| (3..=8).contains(&p.len())) {
                            value.push(p.to_ascii_lowercase());
                            at += 1;
                        }
                        if value.is_empty() {
                            return None;
                        }
                        let key = key.to_ascii_lowercase();
                        if tag.transform_fields.iter().any(|(k, _)| *k == key) {
                            return None;
                        }
                        tag.transform_fields.push((key, value.join("-")));
                    }
                    if at == start {
                        return None;
                    }
                }
                _ => {
                    while parts.get(at).is_some_and(|p| p.len() >= 2) {
                        at += 1;
                    }
                    if at == start {
                        return None;
                    }
                    tag.other.push((c, parts[start..at].join("-").to_ascii_lowercase()));
                }
            }
        }
        Some(tag)
    }

    pub fn canonicalize(&mut self) {
        canonical_id(&mut self.id);
        if let Some(lang) = &mut self.transform_lang {
            canonical_id(lang);
        }
        let ukeys = LOCALE.section("ukey");
        let sd = LOCALE.section("sd");
        for (key, value) in &mut self.keywords {
            if let Some(v) = ukeys.get(&format!("{key}-{value}")) {
                *value = v.to_string();
            }
            if key == "sd" || key == "rg" {
                if let Some(v) = sd.get(value) {
                    *value = v.to_string();
                }
            }
            if value == "true" {
                value.clear();
            }
        }
        self.keywords.sort();
        self.attributes.sort();
        let tkeys = LOCALE.section("tkey");
        for (key, value) in &mut self.transform_fields {
            if let Some(v) = tkeys.get(&format!("{key}-{value}")) {
                *value = v.to_string();
            }
        }
        self.transform_fields.sort();
        self.other.sort();
    }

    pub fn base_name(&self) -> String {
        self.id.to_string()
    }

    pub fn unicode_extension(&self) -> Option<String> {
        if !self.has_unicode {
            return None;
        }
        let mut out = String::from("u");
        for a in &self.attributes {
            out.push('-');
            out.push_str(a);
        }
        for (k, v) in &self.keywords {
            out.push('-');
            out.push_str(k);
            if !v.is_empty() {
                out.push('-');
                out.push_str(v);
            }
        }
        Some(out)
    }

    pub fn keyword(&self, key: &str) -> Option<&str> {
        self.keywords.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    pub fn set_keyword(&mut self, key: &str, value: Option<&str>) {
        self.keywords.retain(|(k, _)| k != key);
        if let Some(v) = value {
            self.has_unicode = true;
            self.keywords.push((key.to_string(), v.to_string()));
            self.keywords.sort();
        } else if self.keywords.is_empty() && self.attributes.is_empty() {
            self.has_unicode = false;
        }
    }
}

impl std::fmt::Display for LangId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.language)?;
        if let Some(s) = &self.script {
            write!(f, "-{s}")?;
        }
        if let Some(r) = &self.region {
            write!(f, "-{r}")?;
        }
        for v in &self.variants {
            write!(f, "-{v}")?;
        }
        Ok(())
    }
}

impl std::fmt::Display for Tag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.id)?;
        let mut singles: Vec<(char, String)> = self.other.clone();
        if let Some(u) = self.unicode_extension() {
            singles.push(('u', u));
        }
        if self.has_transform {
            let mut t = String::from("t");
            if let Some(l) = &self.transform_lang {
                t.push('-');
                t.push_str(&l.to_string().to_ascii_lowercase());
            }
            for (k, v) in &self.transform_fields {
                t.push('-');
                t.push_str(k);
                t.push('-');
                t.push_str(v);
            }
            singles.push(('t', t));
        }
        singles.sort_by_key(|(c, _)| *c);
        for (c, body) in singles {
            if body.starts_with(c) && body.len() >= 1 && (body.len() == 1 || body.as_bytes()[1] == b'-') && (c == 'u' || c == 't') {
                write!(f, "-{body}")?;
            } else {
                write!(f, "-{c}-{body}")?;
            }
        }
        if let Some(p) = &self.private {
            write!(f, "-x-{p}")?;
        }
        Ok(())
    }
}

fn parse_alias(text: &str) -> LangId {
    let mut at = 0;
    let parts: Vec<&str> = text.split('-').collect();
    parse_id(&parts, &mut at, false).unwrap_or_default()
}

pub fn canonical_id(id: &mut LangId) {
    let langvar = LOCALE.section("langvar");
    let mut changed = true;
    let mut rounds = 0;
    while changed && rounds < 4 {
        changed = false;
        rounds += 1;
        for variant in id.variants.clone() {
            if let Some(rule) = langvar.get(&format!("{}-{variant}", id.language)) {
                let to = parse_alias(rule);
                id.variants.retain(|v| *v != variant);
                apply_replacement(id, &to);
                changed = true;
                break;
            }
        }
        if let Some(region) = id.region.clone() {
            if let Some(rule) = LOCALE.section("langreg").get(&format!("{}-{region}", id.language)) {
                let to = parse_alias(rule);
                id.region = None;
                apply_replacement(id, &to);
                changed = true;
            }
        }
        if let Some(rule) = LOCALE.section("lang").get(&id.language) {
            let to = parse_alias(rule);
            apply_replacement(id, &to);
            changed = true;
        }
    }
    if let Some(script) = &id.script {
        if let Some(to) = LOCALE.section("script").get(script) {
            id.script = Some(to.to_string());
        }
    }
    if let Some(region) = id.region.clone() {
        if let Some(list) = LOCALE.section("region").get(&region) {
            let candidates: Vec<&str> = list.split(',').collect();
            let chosen = if candidates.len() > 1 {
                let likely = super::likely::maximize_id(&LangId { language: id.language.clone(), script: id.script.clone(), region: None, variants: Vec::new() });
                likely.region.and_then(|r| candidates.iter().find(|c| **c == r).map(|c| c.to_string())).unwrap_or_else(|| candidates[0].to_string())
            } else {
                candidates[0].to_string()
            };
            id.region = Some(chosen);
        }
    }
    let variant_alias = LOCALE.section("variant");
    if let Some(rule) = LOCALE.section("variants").get(&id.variants.join("-")) {
        id.variants = rule.split('-').filter(|v| !v.is_empty()).map(String::from).collect();
    }
    for v in &mut id.variants {
        if let Some(to) = variant_alias.get(v).filter(|to| is_variant(to)) {
            *v = to.to_string();
        }
    }
    id.variants.sort();
    id.variants.dedup();
}

fn apply_replacement(id: &mut LangId, to: &LangId) {
    id.language = to.language.clone();
    if id.script.is_none() {
        id.script = to.script.clone();
    }
    if id.region.is_none() {
        id.region = to.region.clone();
    }
    for v in &to.variants {
        if !id.variants.contains(v) {
            id.variants.push(v.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canonical(text: &str) -> Option<String> {
        let mut tag = Tag::parse(text)?;
        tag.canonicalize();
        Some(tag.to_string())
    }

    #[test]
    fn cases_parts() {
        assert_eq!(canonical("EN-lAtN-us").as_deref(), Some("en-Latn-US"));
    }

    #[test]
    fn rejects_malformed() {
        for bad in ["", "e", "en-", "en_US", "en-u", "en-a", "en-x", "i-klingon", "en-emodeng-emodeng", "hans-cmn-cn", "da-u-", "en-u-ca-gregory-u-nu-latn"] {
            assert_eq!(canonical(bad), None, "{bad}");
        }
    }

    #[test]
    fn orders_extensions() {
        assert_eq!(canonical("en-x-a-u-nu-latn").as_deref(), Some("en-x-a-u-nu-latn"));
        assert_eq!(canonical("en-u-nu-latn-ca-gregory-t-fr-m0-names").as_deref(), Some("en-t-fr-m0-prprname-u-ca-gregory-nu-latn"));
    }
}
