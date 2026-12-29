//! Plural categories from CLDR rule text.
use super::data::File;

pub static NUMBERS: File = File::new(include_str!("data/numbers.dat"));

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Operands {
    pub integer: u128,
    pub visible: u32,
    pub trimmed: u32,
    pub fraction: u128,
    pub trimmed_fraction: u128,
    pub exponent: u32,
    pub whole: u128,
}

impl Operands {
    pub fn from_digits(integer: &str, fraction: &str, exponent: u32) -> Operands {
        let trimmed = fraction.trim_end_matches('0');
        let parse = |s: &str| s.bytes().fold(0u128, |a, b| a.saturating_mul(10).saturating_add(u128::from(b - b'0')));
        let low = &integer[integer.len().saturating_sub(18)..];
        let whole = if integer.len() > 18 { format!("{:.0}", integer.parse::<f64>().unwrap_or(0.0)).parse::<u128>().unwrap_or(u128::MAX) } else { parse(integer) };
        Operands { integer: parse(low), visible: fraction.len() as u32, trimmed: trimmed.len() as u32, fraction: parse(fraction), trimmed_fraction: parse(trimmed), exponent, whole }
    }

    fn get(&self, op: u8) -> Option<u128> {
        Some(match op {
            b'n' => {
                if self.trimmed_fraction != 0 {
                    return None;
                }
                self.whole
            }
            b'i' => self.integer,
            b'v' => u128::from(self.visible),
            b'w' => u128::from(self.trimmed),
            b'f' => self.fraction,
            b't' => self.trimmed_fraction,
            _ => u128::from(self.exponent),
        })
    }
}

fn relation(text: &str, o: &Operands) -> bool {
    let (left, negate, right) = if let Some((l, r)) = text.split_once(" != ") { (l, true, r) } else if let Some((l, r)) = text.split_once(" = ") { (l, false, r) } else { return false };
    let (name, modulo) = match left.split_once(" % ") {
        Some((n, m)) => (n, m.parse::<u128>().ok()),
        None => (left, None),
    };
    let hit = match o.get(name.as_bytes()[0]) {
        None => false,
        Some(mut x) => {
            if let Some(m) = modulo.filter(|m| *m != 0) {
                x %= m;
            }
            right.split(',').any(|range| match range.split_once("..") {
                Some((a, b)) => matches!((a.parse::<u128>(), b.parse::<u128>()), (Ok(a), Ok(b)) if x >= a && x <= b),
                None => range.parse::<u128>() == Ok(x),
            })
        }
    };
    hit != negate
}

fn matches(rule: &str, o: &Operands) -> bool {
    rule.split(" or ").any(|and| and.split(" and ").all(|r| relation(r, o)))
}

pub fn rule_text(language: &str, ordinal: bool) -> &'static str {
    let data = NUMBERS.section("nplural");
    let row = data.get(language).or_else(|| data.get(language.split('-').next().unwrap_or(language))).unwrap_or("|");
    let (cardinal, ord) = row.split_once('|').unwrap_or((row, ""));
    if ordinal { ord } else { cardinal }
}

pub fn select(language: &str, ordinal: bool, o: &Operands) -> &'static str {
    for entry in rule_text(language, ordinal).split(';').filter(|e| !e.is_empty()) {
        if let Some((category, rule)) = entry.split_once(':') {
            if matches(rule, o) {
                return category_name(category);
            }
        }
    }
    "other"
}

fn category_name(text: &str) -> &'static str {
    match text {
        "zero" => "zero",
        "one" => "one",
        "two" => "two",
        "few" => "few",
        "many" => "many",
        _ => "other",
    }
}

pub fn categories(language: &str, ordinal: bool) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = rule_text(language, ordinal).split(';').filter_map(|e| e.split_once(':').map(|(c, _)| category_name(c))).collect();
    out.push("other");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick(rule: &str, int: &str, frac: &str) -> bool {
        matches(rule, &Operands::from_digits(int, frac, 0))
    }

    #[test]
    fn evaluates_rules() {
        assert!(pick("i = 1 and v = 0", "1", ""));
        assert!(!pick("i = 1 and v = 0", "1", "0"));
        assert!(pick("v = 0 and i % 10 = 2..4 and i % 100 != 12..14", "22", ""));
        assert!(!pick("v = 0 and i % 10 = 2..4 and i % 100 != 12..14", "12", ""));
        assert!(!pick("n = 1", "1", "5"));
        assert!(pick("n = 1 or t != 0 and i = 0,1", "1", "5"));
    }
}
