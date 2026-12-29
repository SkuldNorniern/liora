//! `Intl.DurationFormat`: ten duration fields to parts.
use super::decimal::Value;
use super::list::{self, lookup};
use super::numfmt::{self, Config, Part};

pub const UNITS: [&str; 10] = ["year", "month", "week", "day", "hour", "minute", "second", "millisecond", "microsecond", "nanosecond"];

struct Field {
    style: String,
    display_auto: bool,
    value: i128,
}

pub struct Request {
    pub locale: String,
    pub nu: String,
    pub style: String,
    pub fractional: Option<usize>,
    fields: Vec<Field>,
}

impl Request {
    pub fn parse(text: &str, values: &str) -> Request {
        let mut r = Request { locale: "en".into(), nu: "latn".into(), style: "short".into(), fractional: None, fields: Vec::new() };
        let mut styles = Vec::new();
        for pair in text.split(';') {
            let Some((k, v)) = pair.split_once('=') else { continue };
            match k {
                "loc" => r.locale = v.into(),
                "nu" => r.nu = v.into(),
                "st" => r.style = v.into(),
                "fd" => r.fractional = v.parse().ok(),
                "u" => styles = v.split(',').map(|s| s.to_string()).collect(),
                _ => {}
            }
        }
        for (i, value) in values.split(',').enumerate() {
            let spec = styles.get(i).map(String::as_str).unwrap_or("short/a");
            let (style, display) = spec.split_once('/').unwrap_or((spec, "a"));
            r.fields.push(Field { style: style.into(), display_auto: display == "a", value: value.parse().unwrap_or(0) });
        }
        r
    }
}

fn fractional_value(r: &Request, unit: usize) -> String {
    let exponent = match unit {
        6 => 9,
        7 => 6,
        _ => 3,
    };
    let mut ns: i128 = 0;
    for i in unit..10 {
        ns += r.fields[i].value * 10i128.pow(9 - 3 * (i as u32 - 6));
    }
    let e = 10i128.pow(exponent);
    let q = ns / e;
    let rem = (ns % e).abs();
    let frac = format!("{:0width$}", rem, width = exponent as usize);
    let frac = frac.trim_end_matches('0');
    let sign = if ns < 0 && q == 0 { "-" } else { "" };
    if frac.is_empty() {
        format!("{sign}{q}")
    } else {
        format!("{sign}{q}.{frac}")
    }
}

pub fn format_parts(r: &Request) -> Vec<Part> {
    let mut result: Vec<Vec<Part>> = Vec::new();
    let mut need_separator = false;
    let mut display_negative = true;
    let negative = r.fields.iter().any(|f| f.value < 0);
    let separator = lookup("df", &r.locale, "sep").unwrap_or(":");
    for unit in 0..10 {
        let f = &r.fields[unit];
        let mut value = f.value.to_string();
        let mut cfg = format!("loc={};nu={}", r.locale, r.nu);
        let mut done = false;
        if (6..9).contains(&unit) && r.fields[unit + 1].style == "numeric" {
            value = fractional_value(r, unit);
            let digits = r.fractional.unwrap_or(9);
            let minimum = r.fractional.unwrap_or(0);
            cfg.push_str(&format!(";maxf={digits};minf={minimum};rm=trunc"));
            done = true;
        }
        let mut required = false;
        if unit == 5 && need_separator {
            let zero = |i: usize| r.fields[i].value == 0;
            required = !r.fields[6].display_auto || !zero(6) || !zero(7) || !zero(8) || !zero(9);
        }
        let zero_value = value.trim_start_matches('-').chars().all(|c| c == '0' || c == '.');
        if !zero_value || !f.display_auto || required {
            if display_negative {
                display_negative = false;
                if zero_value && negative {
                    value = "-0".into();
                }
            } else {
                cfg.push_str(";sign=never");
            }
            if f.style == "2-digit" {
                cfg.push_str(";mini=2");
            }
            if f.style != "numeric" && f.style != "2-digit" {
                cfg.push_str(&format!(";style=unit;unit={};ud={}", UNITS[unit], f.style));
            } else {
                cfg.push_str(";grp=false");
            }
            let config = Config::parse(&cfg);
            let parts = numfmt::format_to_parts(&config, &Value::parse(&value));
            let mut list: Vec<Part> = if need_separator { result.pop().unwrap_or_default() } else { Vec::new() };
            if need_separator {
                list.push(Part { kind: "literal", value: separator.to_string(), source: 0 });
            }
            for p in parts {
                list.push(Part { kind: p.kind, value: p.value, source: unit as u8 + 1 });
            }
            if !need_separator && (f.style == "2-digit" || f.style == "numeric") {
                need_separator = true;
            }
            result.push(list);
        }
        if done {
            break;
        }
    }
    let list_style = if r.style == "digital" { "short" } else { r.style.as_str() };
    let strings: Vec<String> = result.iter().map(|parts| parts.iter().map(|p| p.value.as_str()).collect()).collect();
    let mut flattened = Vec::new();
    let mut pending = result.into_iter();
    for p in list::list_parts(&r.locale, "unit", list_style, &strings) {
        if p.kind == "element" {
            flattened.extend(pending.next().unwrap_or_default());
        } else {
            flattened.push(p);
        }
    }
    flattened
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(options: &str, values: &str) -> String {
        format_parts(&Request::parse(options, values)).iter().map(|p| p.value.as_str()).collect()
    }

    #[test]
    fn digital_joins_with_separator() {
        let styles = "u=short/a,short/a,short/a,short/a,numeric/a,2-digit/a,2-digit/a,numeric/a,numeric/a,numeric/a";
        assert_eq!(run(&format!("loc=en;st=digital;{styles}"), "0,0,0,0,1,2,3,0,0,0"), "1:02:03");
    }

    #[test]
    fn long_style_lists_units() {
        let styles = "u=long/a,long/a,long/a,long/a,long/a,long/a,long/a,long/a,long/a,long/a";
        assert_eq!(run(&format!("loc=en;st=long;{styles}"), "0,0,0,2,3,0,0,0,0,0"), "2 days, 3 hours");
    }
}
