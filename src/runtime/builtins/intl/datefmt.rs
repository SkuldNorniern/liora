//! `Intl.DateTimeFormat`: an instant to parts, from the pattern data of a language.
use super::data::{File, Section};
use super::numfmt::{self, Part};
use super::plural::NUMBERS;
use crate::runtime::builtins::temporal::calendar::Calendar;
use crate::runtime::builtins::temporal::iso::{from_epoch_days, Date};

pub static DATES: File = File::new(include_str!("data/dates.dat"));

const SEP: char = '\u{1f}';
const MS_PER_DAY: i64 = 86_400_000;

fn get_exact(locale: &str, cal: &str, key: &str) -> Option<&'static str> {
    lookup(locale, cal, key)
}

thread_local! {
    static MEMO: std::cell::RefCell<std::collections::HashMap<String, Option<&'static str>>> = std::cell::RefCell::new(std::collections::HashMap::new());
}

pub fn get(locale: &str, cal: &str, key: &str) -> Option<&'static str> {
    let id = format!("{locale}\u{1f}{cal}\u{1f}{key}");
    if let Some(found) = MEMO.with(|memo| memo.borrow().get(&id).copied()) {
        return found;
    }
    let found = lookup(locale, cal, key).or_else(|| if cal != "gregory" && !locale.starts_with("en") { lookup("en", cal, key) } else { None });
    MEMO.with(|memo| {
        let mut memo = memo.borrow_mut();
        if memo.len() > 4096 {
            memo.clear();
        }
        memo.insert(id, found);
    });
    found
}

fn widen(pattern: &str, letter: char, from: usize, to: usize) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\'' {
            let mut j = i + 1;
            while j < chars.len() && !(chars[j] == '\'' && chars.get(j + 1) != Some(&'\'')) {
                j += if chars[j] == '\'' { 2 } else { 1 };
            }
            out.extend(&chars[i..(j + 1).min(chars.len())]);
            i = j + 1;
        } else if ch == letter {
            let mut j = i;
            while j < chars.len() && chars[j] == letter {
                j += 1;
            }
            if j - i == from {
                out.extend(std::iter::repeat(letter).take(to));
            } else {
                out.extend(&chars[i..j]);
            }
            i = j;
        } else {
            out.push(ch);
            i += 1;
        }
    }
    out
}

fn predicted(locale: &str, cal: &str, skeleton: &str) -> Option<String> {
    let weekday = skeleton.contains("EEEE");
    let month = skeleton.contains("MMMM");
    let mut tries: Vec<(String, bool, bool)> = Vec::new();
    if weekday {
        tries.push((skeleton.replace("EEEE", "E"), true, false));
    }
    if month {
        tries.push((skeleton.replace("MMMM", "MMM"), false, true));
    }
    if weekday && month {
        tries.push((skeleton.replace("EEEE", "E").replace("MMMM", "MMM"), true, true));
    }
    for (base, w, m) in tries {
        let Some(found) = get_exact(locale, cal, &format!("s.{base}")) else { continue };
        let mut pattern = found.to_string();
        if w {
            pattern = widen(&pattern, 'E', 1, 4);
        }
        if m {
            pattern = widen(&pattern, 'M', 3, 4);
        }
        return Some(pattern);
    }
    None
}

fn collapse(skeleton: &str) -> String {
    let mut out = String::new();
    for ch in skeleton.chars() {
        if matches!(ch, 'h' | 'H' | 'm' | 's') && out.ends_with(ch) {
            continue;
        }
        out.push(ch);
    }
    out
}

pub fn skeleton_pattern(locale: &str, cal: &str, skeleton: &str) -> Option<String> {
    lookup(locale, cal, &format!("s.{skeleton}"))
        .map(str::to_string)
        .or_else(|| predicted(locale, cal, skeleton))
        .or_else(|| {
            let short = collapse(skeleton);
            (short != skeleton).then(|| skeleton_pattern(locale, cal, &short)).flatten()
        })
        .or_else(|| if cal != "gregory" && !locale.starts_with("en") { skeleton_pattern("en", cal, skeleton) } else { None })
}

fn has_era(cal: &str) -> bool {
    !matches!(cal, "gregory" | "iso8601" | "chinese" | "dangi")
}

fn resolve(value: &'static str) -> &'static str {
    match value.strip_prefix('=') {
        Some(id) => DATES.section("pool").get(id).unwrap_or(""),
        None => value,
    }
}

fn level(dates: Section, tag: &str, cal: &str, key: &str) -> Option<&'static str> {
    let find = |c: &str, k: &str| dates.get(&format!("{tag}/{c}/{k}")).map(resolve);
    if let Some(v) = find(cal, key) {
        return Some(v);
    }
    if cal == "gregory" {
        return None;
    }
    if has_era(cal) {
        if let Some(rest) = key.strip_prefix("s.").filter(|r| r.contains('y') && !r.contains('G')) {
            let era = format!("s.G{rest}");
            if let Some(v) = find(cal, &era).or_else(|| find("gregory", &era)) {
                return Some(v);
            }
        }
    }
    find("gregory", key)
}

fn lookup(locale: &str, cal: &str, key: &str) -> Option<&'static str> {
    let dates = DATES.section("dates");
    let parents = DATES.section("dparent");
    let mut tag = locale.to_string();
    for _ in 0..8 {
        if let Some(v) = level(dates, &tag, cal, key) {
            return Some(v);
        }
        tag = match parents.get(&tag) {
            Some(p) => p.to_string(),
            None => match tag.rsplit_once('-') {
                Some((head, _)) if !head.is_empty() => head.to_string(),
                _ => return None,
            },
        };
    }
    None
}

#[derive(Default, Clone, Debug)]
pub struct Request {
    pub weekday: String,
    pub era: String,
    pub year: String,
    pub month: String,
    pub day: String,
    pub day_period: String,
    pub hour: String,
    pub minute: String,
    pub second: String,
    pub fsd: usize,
    pub zone_name: String,
    pub date_style: String,
    pub time_style: String,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub locale: String,
    pub calendar: String,
    pub nu: String,
    pub hour_cycle: String,
    pub zone: String,
    pub req: Request,
}

impl Config {
    pub fn parse(text: &str) -> Config {
        let mut c = Config { locale: "en".into(), calendar: "gregory".into(), nu: "latn".into(), hour_cycle: "h12".into(), zone: "UTC".into(), req: Request::default() };
        for pair in text.split(';') {
            let Some((k, v)) = pair.split_once('=') else { continue };
            let v = v.to_string();
            match k {
                "loc" => c.locale = v,
                "cal" => c.calendar = v,
                "nu" => c.nu = v,
                "hc" => c.hour_cycle = v,
                "tz" => c.zone = v,
                "weekday" => c.req.weekday = v,
                "era" => c.req.era = v,
                "year" => c.req.year = v,
                "month" => c.req.month = v,
                "day" => c.req.day = v,
                "dayPeriod" => c.req.day_period = v,
                "hour" => c.req.hour = v,
                "minute" => c.req.minute = v,
                "second" => c.req.second = v,
                "fsd" => c.req.fsd = v.parse().unwrap_or(0),
                "tzn" => c.req.zone_name = v,
                "ds" => c.req.date_style = v,
                "ts" => c.req.time_style = v,
                _ => {}
            }
        }
        c
    }
}

fn twelve(hour_cycle: &str) -> bool {
    matches!(hour_cycle, "h11" | "h12")
}

fn tz_letters(name: &str) -> &'static str {
    match name {
        "short" => "z",
        "long" => "zzzz",
        "shortOffset" => "O",
        "longOffset" => "OOOO",
        "shortGeneric" => "v",
        "longGeneric" => "vvvv",
        _ => "",
    }
}

fn date_skeleton(r: &Request, calendar: &str) -> String {
    let mut s = String::new();
    if !r.era.is_empty() && !matches!(calendar, "chinese" | "dangi") {
        s.push('G');
    }
    if !r.year.is_empty() {
        s.push('y');
    }
    match r.month.as_str() {
        "" => {}
        "long" => s.push_str("MMMM"),
        "short" | "narrow" => s.push_str("MMM"),
        _ => s.push('M'),
    }
    if !r.day.is_empty() {
        s.push('d');
    }
    match r.weekday.as_str() {
        "" => {}
        "long" => s.push_str("EEEE"),
        _ => s.push('E'),
    }
    s
}

fn time_skeleton(r: &Request, hour_cycle: &str, with_zone: bool) -> String {
    let mut s = String::new();
    let period_applies = r.hour.is_empty() || twelve(hour_cycle);
    match r.day_period.as_str() {
        _ if !period_applies => {}
        "" => {}
        "long" => s.push_str("BBBB"),
        "narrow" => s.push_str("BBBBB"),
        _ => s.push('B'),
    }
    if !r.hour.is_empty() {
        let letter = if twelve(hour_cycle) { 'h' } else { 'H' };
        s.push(letter);
        if r.hour == "2-digit" {
            s.push(letter);
        }
    }
    if !r.minute.is_empty() {
        s.push('m');
        if r.minute == "2-digit" {
            s.push('m');
        }
    }
    if !r.second.is_empty() {
        s.push('s');
        if r.second == "2-digit" {
            s.push('s');
        }
    }
    if with_zone {
        s.push_str(tz_letters(&r.zone_name));
    }
    s
}

struct Field {
    letter: char,
    count: usize,
}

enum Token {
    Literal(String),
    Field(Field),
}

fn tokenize(pattern: &str) -> Vec<Token> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = Vec::new();
    let mut literal = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            if chars.get(i + 1) == Some(&'\'') {
                literal.push('\'');
                i += 2;
                continue;
            }
            i += 1;
            while i < chars.len() {
                if chars[i] == '\'' {
                    if chars.get(i + 1) == Some(&'\'') {
                        literal.push('\'');
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                literal.push(chars[i]);
                i += 1;
            }
            continue;
        }
        if c.is_ascii_alphabetic() {
            if !literal.is_empty() {
                out.push(Token::Literal(std::mem::take(&mut literal)));
            }
            let mut count = 0;
            while chars.get(i) == Some(&c) {
                count += 1;
                i += 1;
            }
            out.push(Token::Field(Field { letter: c, count }));
            continue;
        }
        literal.push(c);
        i += 1;
    }
    if !literal.is_empty() {
        out.push(Token::Literal(literal));
    }
    out
}

fn quote(text: &str) -> String {
    let doubled = text.replace('\'', "''");
    if doubled.chars().any(|c| c.is_ascii_alphabetic()) {
        format!("'{doubled}'")
    } else {
        doubled
    }
}

fn adjust(pattern: &str, c: &Config) -> String {
    let r = &c.req;
    let mut out = String::new();
    for token in tokenize(pattern) {
        match token {
            Token::Literal(text) => out.push_str(&quote(&text)),
            Token::Field(Field { letter, count }) => {
                let mut n = count;
                let mut l = letter;
                match letter {
                    'y' if r.year == "2-digit" && n == 1 => n = 2,
                    'M' | 'L' => match r.month.as_str() {
                        "2-digit" if n == 1 => n = 2,
                        "narrow" => {
                            n = 5;
                            if r.day.is_empty() && r.year.is_empty() && r.weekday.is_empty() {
                                l = 'L';
                            }
                        }
                        _ => {}
                    },
                    'd' if r.day == "2-digit" && n == 1 => n = 2,
                    'E' | 'c' => match r.weekday.as_str() {
                        "narrow" => n = 5,
                        "long" => n = 4,
                        "short" if n > 3 => n = 1,
                        _ => {}
                    },
                    'G' => match r.era.as_str() {
                        "long" => n = 4,
                        "narrow" => n = 5,
                        _ => {}
                    },
                    'h' | 'H' => {
                        if r.hour == "2-digit" && n == 1 {
                            n = 2;
                        }
                        l = match (letter, c.hour_cycle.as_str()) {
                            ('h', "h11") => 'K',
                            ('H', "h24") => 'k',
                            ('h', "h23") => 'H',
                            ('H', "h12") => 'h',
                            ('H', "h11") => 'K',
                            ('h', "h24") => 'k',
                            _ => letter,
                        };
                    }
                    'B' => match r.day_period.as_str() {
                        "long" => n = 4,
                        "narrow" => n = 5,
                        _ => n = 1,
                    },
                    _ => {}
                }
                for _ in 0..n {
                    out.push(l);
                }
            }
        }
    }
    out
}

fn add_fraction(pattern: &str, c: &Config) -> String {
    let n = c.req.fsd;
    if n == 0 {
        return pattern.to_string();
    }
    let decimal = numfmt::decimal_symbol(&c.locale, &c.nu);
    let decimal = decimal.as_str();
    let tail = "S".repeat(n);
    let mut out = String::new();
    let mut done = false;
    for token in tokenize(pattern) {
        match token {
            Token::Literal(text) => out.push_str(&quote(&text)),
            Token::Field(Field { letter, count }) => {
                for _ in 0..count {
                    out.push(letter);
                }
                if letter == 's' && !done {
                    out.push_str(&quote(decimal));
                    out.push_str(&tail);
                    done = true;
                }
            }
        }
    }
    if !done {
        if out.is_empty() {
            out = tail;
        } else {
            out = format!("{out}{}", quote(decimal)) + &tail;
        }
    }
    out
}

fn style_hour(c: &Config) -> &'static str {
    if twelve(&c.hour_cycle) {
        "h"
    } else {
        "H"
    }
}

fn glue_class(r: &Request) -> &'static str {
    match (r.month.as_str(), !r.weekday.is_empty()) {
        ("long", true) => "full",
        ("long", false) => "long",
        ("short" | "narrow", _) => "medium",
        _ => "short",
    }
}

fn glue(c: &Config, key: &str, date: &str, time: &str) -> String {
    let template = get(&c.locale, &c.calendar, key).unwrap_or("{1} {0}");
    let mut out = String::new();
    let mut rest = template;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("{0}") {
            out.push_str(time);
            rest = after;
        } else if let Some(after) = rest.strip_prefix("{1}") {
            out.push_str(date);
            rest = after;
        } else {
            let end = rest.find('{').filter(|i| *i > 0).unwrap_or(rest.len().max(1));
            let (head, tail) = rest.split_at(end.min(rest.len()));
            out.push_str(head);
            rest = tail;
        }
    }
    out
}

pub fn pattern(c: &Config) -> String {
    pattern_with(c, None)
}

fn pattern_with(c: &Config, glue_key: Option<&str>) -> String {
    let r = &c.req;
    let cal = c.calendar.as_str();
    let raw = if !r.date_style.is_empty() || !r.time_style.is_empty() {
        let date = (!r.date_style.is_empty()).then(|| get(&c.locale, cal, &format!("ds.{}", r.date_style)).unwrap_or("y-MM-dd").to_string());
        let time = (!r.time_style.is_empty()).then(|| get(&c.locale, cal, &format!("ts.{}{}", r.time_style, style_hour(c))).unwrap_or("HH:mm:ss").to_string());
        match (date, time) {
            (Some(d), Some(t)) => glue(c, &glue_key.map_or_else(|| format!("gs.{}", r.date_style), str::to_string), &d, &t),
            (Some(d), None) => d,
            (None, Some(t)) => t,
            (None, None) => String::new(),
        }
    } else {
        let dsk = date_skeleton(r, &c.calendar);
        let weekday_only = dsk == "E" || dsk == "EEEE";
        let with_time = !r.hour.is_empty() || !r.minute.is_empty() || !r.second.is_empty() || !r.day_period.is_empty() || !r.zone_name.is_empty();
        let tsk = time_skeleton(r, &c.hour_cycle, true);
        let tz_only = tsk == tz_letters(&r.zone_name) && !tsk.is_empty();
        let time_pattern = |sk: &str| -> String {
            if let Some(p) = skeleton_pattern(&c.locale, "gregory", sk) {
                return p;
            }
            let tz = tz_letters(&r.zone_name);
            let base = sk.strip_suffix(tz).unwrap_or(sk);
            if tz.is_empty() || base.is_empty() {
                return sk.to_string();
            }
            let body = skeleton_pattern(&c.locale, "gregory", base).unwrap_or_else(|| base.to_string());
            format!("{body} {tz}")
        };
        if dsk.is_empty() {
            if tsk.is_empty() {
                String::new()
            } else if tz_only {
                tsk
            } else {
                time_pattern(&tsk)
            }
        } else if !with_time {
            skeleton_pattern(&c.locale, cal, &dsk).unwrap_or_else(|| "y-MM-dd".to_string())
        } else if weekday_only && !tz_only && skeleton_pattern(&c.locale, "gregory", &format!("{dsk}{tsk}")).is_some() {
            skeleton_pattern(&c.locale, "gregory", &format!("{dsk}{tsk}")).unwrap_or_default()
        } else {
            let date = skeleton_pattern(&c.locale, cal, &dsk).unwrap_or_else(|| "y-MM-dd".to_string());
            let time = if tz_only { tsk } else { time_pattern(&tsk) };
            let class = glue_class(r);
            glue(c, &glue_key.map_or_else(|| format!("g.{class}"), str::to_string), &date, &time)
        }
    };
    add_fraction(&adjust(&raw, c), c)
}

pub struct Moment {
    pub days: i64,
    pub minutes_of_day: i64,
    pub hour: i64,
    pub minute: i64,
    pub second: i64,
    pub millisecond: i64,
}

pub fn moment(ms: i128, offset_ms: i64) -> Moment {
    let local = ms + i128::from(offset_ms);
    let days = local.div_euclid(i128::from(MS_PER_DAY)) as i64;
    let within = local.rem_euclid(i128::from(MS_PER_DAY)) as i64;
    Moment { days, minutes_of_day: within / 60_000, hour: within / 3_600_000, minute: within / 60_000 % 60, second: within / 1000 % 60, millisecond: within % 1000 }
}

pub struct Calendrical {
    pub year: i64,
    pub era: Option<&'static str>,
    pub era_year: i64,
    pub month_code: String,
    pub month: i64,
    pub day: i64,
}

pub fn calendrical(cal: &str, days: i64) -> Calendrical {
    if cal == "buddhist" && days < -141_427 {
        let c = days + 2_440_588 + 32_082;
        let d = (4 * c + 3).div_euclid(1461);
        let e = c - (1461 * d).div_euclid(4);
        let m = (5 * e + 2).div_euclid(153);
        let day = e - (153 * m + 2).div_euclid(5) + 1;
        let month = m + 3 - 12 * m.div_euclid(10);
        let year = d - 4800 + m.div_euclid(10) + 543;
        return Calendrical { year, era: Some("be"), era_year: year, month_code: format!("M{month:02}"), month, day };
    }
    let date = from_epoch_days(days);
    if let Ok(calendar) = Calendar::canonical(cal) {
        if (Date::from_days(days)).is_ok() {
            let era = calendar.era(date);
            let year = calendar.year(date);
            let era_year = calendar.era_year(date).unwrap_or(if cal == "iso8601" && year <= 0 { 1 - year } else { year });
            return Calendrical { year, era, era_year, month_code: calendar.month_code(date), month: calendar.month(date), day: calendar.day(date) };
        }
    }
    let year = i64::from(date.year);
    Calendrical { year, era: Some(if year > 0 { "ce" } else { "bce" }), era_year: if year > 0 { year } else { 1 - year }, month_code: format!("M{:02}", date.month), month: i64::from(date.month), day: i64::from(date.day) }
}

fn list(locale: &str, cal: &str, key: &str) -> Vec<&'static str> {
    get(locale, cal, key).map(|v| v.split(SEP).collect()).unwrap_or_default()
}

fn width(count: usize) -> char {
    match count {
        5 => 'n',
        4 => 'w',
        _ => 'a',
    }
}

fn pad(value: i64, count: usize) -> String {
    format!("{:0width$}", value, width = count)
}

pub struct Zone<'a> {
    pub id: &'a str,
    pub offset_ms: i64,
}

fn offset_text(c: &Config, long: bool, offset_ms: i64) -> String {
    let samples = list(&c.locale, "gregory", "tzo");
    let base = if long { 5 } else { 0 };
    let minutes = offset_ms.abs() / 60_000;
    let (h, m) = (minutes / 60, minutes % 60);
    if minutes == 0 {
        return samples.get(base + 4).copied().unwrap_or("GMT").to_string();
    }
    let index = base + if offset_ms > 0 { usize::from(m != 0) } else { 2 + usize::from(m != 0) };
    let sample = samples.get(index).copied().unwrap_or(if offset_ms > 0 { "GMT+" } else { "GMT-" });
    let chars: Vec<char> = sample.chars().collect();
    let Some(start) = chars.iter().position(|c| c.is_ascii_digit()) else { return sample.to_string() };
    let mut end = start;
    while end < chars.len() && (chars[end].is_ascii_digit() || (matches!(chars[end], ':' | '.') && chars.get(end + 1).is_some_and(|d| d.is_ascii_digit()))) {
        end += 1;
    }
    let colon = chars[start..end].iter().find(|c| matches!(c, ':' | '.')).copied().unwrap_or(':');
    let number = if long {
        format!("{:02}{colon}{:02}", h, m)
    } else if m != 0 {
        format!("{h}{colon}{:02}", m)
    } else {
        h.to_string()
    };
    let head: String = chars[..start].iter().collect();
    let tail: String = chars[end..].iter().collect();
    format!("{head}{number}{tail}")
}

fn zone_text(c: &Config, letters: &str, zone: &Zone, ms: i128) -> String {
    let utc = matches!(zone.id, "UTC" | "Etc/UTC" | "Etc/GMT" | "GMT");
    let greenwich = zone.id == "+00:00" && zone.offset_ms == 0;
    match letters {
        "O" => offset_text(c, false, zone.offset_ms),
        "OOOO" => offset_text(c, true, zone.offset_ms),
        _ if utc => {
            let names = list(&c.locale, "gregory", "tzu");
            let at = match letters {
                "z" => 0,
                "zzzz" => 1,
                "v" => 2,
                _ => 3,
            };
            names.get(at).copied().unwrap_or("UTC").to_string()
        }
        "z" | "v" | "zzzz" | "vvvv" if greenwich => {
            let names = list(&c.locale, "gregory", "tzg");
            names.get(usize::from(letters.len() == 4)).copied().unwrap_or("GMT").to_string()
        }
        _ => {
            if let Some(name) = zone_name(c, letters, zone, ms) {
                return name;
            }
            offset_text(c, matches!(letters, "zzzz" | "vvvv"), zone.offset_ms)
        }
    }
}

fn zone_name(c: &Config, letters: &str, zone: &Zone, ms: i128) -> Option<String> {
    let entry = get("und", "gregory", &format!("zm.{}", zone.id)).or_else(|| {
        let primary = crate::runtime::builtins::temporal::zone::parse_identifier(zone.id).ok()?.primary_id();
        get("und", "gregory", &format!("zm.{primary}"))
    })?;
    let (group, rest) = entry.split_once(':')?;
    let (standard, from) = rest.split_once(':').unwrap_or((rest, ""));
    if from.parse::<i128>().is_ok_and(|from| ms < from) {
        return None;
    }
    let names = list(&c.locale, "gregory", &format!("zn.{group}"));
    let daylight = zone.offset_ms / 60_000 > standard.parse::<i64>().ok()?;
    let at = usize::from(daylight) * 4 + match letters {
        "z" => 0,
        "zzzz" => 1,
        "v" => 2,
        _ => 3,
    };
    names.get(at).filter(|n| !n.is_empty()).map(|n| n.to_string())
}

pub fn render(c: &Config, pattern: &str, ms: i128, offset_ms: i64, zone: &Zone) -> Vec<Part> {
    let m = moment(ms, offset_ms);
    let cal = calendar_fields(c, &m);
    let digits: Vec<char> = if c.nu == "latn" { Vec::new() } else { NUMBERS.section("nudigits").get(&c.nu).map(|s| s.chars().collect()).unwrap_or_default() };
    let localize = |text: String| -> String {
        if digits.len() == 10 {
            text.chars().map(|ch| ch.to_digit(10).map_or(ch, |d| digits[d as usize])).collect()
        } else {
            text
        }
    };
    let mut out: Vec<Part> = Vec::new();
    let mut push = |kind: &'static str, value: String| {
        let value = if kind == "literal" { value.replace('\u{202f}', " ") } else { value };
        if kind == "literal" {
            if let Some(last) = out.last_mut() {
                if last.kind == "literal" {
                    last.value.push_str(&value);
                    return;
                }
            }
        }
        out.push(Part { kind, value, source: 0 });
    };
    for token in tokenize(pattern) {
        match token {
            Token::Literal(text) => push("literal", text),
            Token::Field(Field { letter, count }) => {
                let hour12 = m.hour % 12;
                match letter {
                    'G' => {
                        let code = cal.era.unwrap_or("");
                        let name = get(&c.locale, &c.calendar, &format!("e.{}.{code}", width(count))).unwrap_or("");
                        push("era", name.to_string());
                    }
                    'y' => {
                        let value = cal.era_year;
                        let text = if c.calendar == "japanese" && value == 1 && c.locale.starts_with("ja") && cal.era.is_some_and(|e| !matches!(e, "ce" | "bce")) {
                            "元".to_string()
                        } else if count == 2 {
                            pad(value.rem_euclid(100), 2)
                        } else {
                            pad(value, count)
                        };
                        push("year", localize(text));
                    }
                    'r' => push("relatedYear", localize(cal.year.to_string())),
                    'U' => {
                        let names = list(&c.locale, &c.calendar, "yn");
                        let at = (cal.year - 4).rem_euclid(60) as usize;
                        push("yearName", names.get(at).copied().unwrap_or("").to_string());
                    }
                    'M' | 'L' => {
                        if count <= 2 {
                            let lunisolar = matches!(c.calendar.as_str(), "chinese" | "dangi");
                            let leap = lunisolar && cal.month_code.ends_with('L');
                            let number = if lunisolar { cal.month_code.trim_start_matches('M').trim_end_matches('L').parse().unwrap_or(cal.month) } else { cal.month };
                            let text = localize(pad(number, count));
                            let text = match (leap, get(&c.locale, &c.calendar, "lm")) {
                                (true, Some(template)) => template.replace("{0}", &text),
                                _ => text,
                            };
                            push("month", text);
                        } else {
                            let codes: Vec<&str> = get("und", &c.calendar, "mc").map(|v| v.split(SEP).collect()).unwrap_or_default();
                            let at = codes.iter().position(|x| *x == cal.month_code);
                            let key = format!("m{}.{}", if letter == 'M' { 'f' } else { 's' }, width(count));
                            let names = list(&c.locale, &c.calendar, &key);
                            push("month", at.and_then(|i| names.get(i)).copied().unwrap_or("").to_string());
                        }
                    }
                    'd' => {
                        let text = pad(cal.day, count);
                        let han = c.locale.starts_with("ja") && matches!(c.calendar.as_str(), "chinese" | "dangi") && matches!(c.req.date_style.as_str(), "full" | "long");
                        push("day", if han { text.chars().map(|ch| ['〇', '一', '二', '三', '四', '五', '六', '七', '八', '九'][ch.to_digit(10).unwrap_or(0) as usize]).collect() } else { localize(text) });
                    }
                    'E' | 'c' => {
                        let key = format!("w{}.{}", if letter == 'E' { 'f' } else { 's' }, width(count));
                        let names = list(&c.locale, "gregory", &key);
                        push("weekday", names.get((m.days + 4).rem_euclid(7) as usize).copied().unwrap_or("").to_string());
                    }
                    'a' => {
                        let names = list(&c.locale, "gregory", "a");
                        push("dayPeriod", names.get(usize::from(m.hour >= 12)).copied().unwrap_or("").to_string());
                    }
                    'B' => {
                        let table = list(&c.locale, "gregory", &format!("b.{}", width(count)));
                        let mut name = "";
                        for entry in table {
                            if let Some((start, text)) = entry.split_once(':') {
                                if start.parse::<i64>().is_ok_and(|s| s <= m.minutes_of_day) {
                                    name = text;
                                }
                            }
                        }
                        push("dayPeriod", name.to_string());
                    }
                    'h' => push("hour", localize(pad(if hour12 == 0 { 12 } else { hour12 }, count))),
                    'H' => push("hour", localize(pad(m.hour, count))),
                    'K' => push("hour", localize(pad(hour12, count))),
                    'k' => push("hour", localize(pad(if m.hour == 0 { 24 } else { m.hour }, count))),
                    'm' => push("minute", localize(pad(m.minute, count))),
                    's' => push("second", localize(pad(m.second, count))),
                    'S' => {
                        let text = format!("{:03}", m.millisecond);
                        push("fractionalSecond", localize(text[..count.min(3)].to_string()));
                    }
                    'z' | 'O' | 'v' => {
                        let letters: String = std::iter::repeat_n(letter, count).collect();
                        push("timeZoneName", zone_text(c, &letters, zone, ms));
                    }
                    _ => {}
                }
            }
        }
    }
    out
}

fn calendar_fields(c: &Config, m: &Moment) -> Calendrical {
    calendrical(&c.calendar, m.days)
}

thread_local! {
    static LAST: std::cell::RefCell<Option<(String, Config, String)>> = const { std::cell::RefCell::new(None) };
}

pub fn format(config: &str, ms: i128, offset_ms: i64) -> Vec<Part> {
    LAST.with(|last| {
        let mut last = last.borrow_mut();
        if last.as_ref().is_none_or(|(key, _, _)| key != config) {
            let c = Config::parse(config);
            let p = pattern(&c);
            *last = Some((config.to_string(), c, p));
        }
        let (_, c, p) = last.as_ref().unwrap();
        let zone = Zone { id: &c.zone, offset_ms };
        render(c, p, ms, offset_ms, &zone)
    })
}

fn skeleton_of(pattern: &str) -> String {
    let (mut g, mut y, mut d, mut z) = (false, false, false, false);
    let (mut h, mut m, mut sec) = (String::new(), String::new(), String::new());
    let (mut month, mut week) = ("", "");
    for token in tokenize(pattern) {
        let Token::Field(Field { letter, count }) = token else { continue };
        let doubled = |c: char| if count >= 2 { format!("{c}{c}") } else { c.to_string() };
        match letter {
            'G' => g = true,
            'y' | 'r' | 'U' => y = true,
            'M' | 'L' => {
                month = match count {
                    1 | 2 => "M",
                    3 => "MMM",
                    _ => "MMMM",
                }
            }
            'd' => d = true,
            'E' | 'c' => week = if count >= 4 { "EEEE" } else { "E" },
            'h' | 'K' => h = doubled('h'),
            'H' | 'k' => h = doubled('H'),
            'm' => m = doubled('m'),
            's' => sec = doubled('s'),
            'z' | 'v' | 'O' => z = true,
            _ => {}
        }
    }
    let mut out = String::new();
    if g {
        out.push('G');
    }
    if y {
        out.push('y');
    }
    out.push_str(month);
    if d {
        out.push('d');
    }
    out.push_str(week);
    out.push_str(&h);
    out.push_str(&m);
    out.push_str(&sec);
    if z {
        out.push('z');
    }
    out
}

fn exact_date_widths(pattern: &str) -> (usize, usize, usize) {
    let (mut y, mut m, mut d) = (0, 0, 0);
    for token in tokenize(pattern) {
        if let Token::Field(Field { letter, count }) = token {
            match letter {
                'y' => y = count,
                'M' | 'L' if count <= 2 => m = count,
                'd' => d = count,
                _ => {}
            }
        }
    }
    (y, m, d)
}

fn fit(pattern: &str, widths: (usize, usize, usize), raise: bool) -> String {
    let mut out = String::new();
    for token in tokenize(pattern) {
        match token {
            Token::Literal(text) => out.push_str(&quote(&text)),
            Token::Field(Field { letter, count }) => {
                let n = match letter {
                    'y' if widths.0 == 2 && count == 1 => 2,
                    'M' | 'L' if raise && count == 1 && widths.1 == 2 => 2,
                    'd' if raise && count == 1 && widths.2 == 2 => 2,
                    _ => count,
                };
                out.extend(std::iter::repeat_n(letter, n));
            }
        }
    }
    out
}

fn style_date_pattern(c: &Config) -> Option<&'static str> {
    if c.req.date_style.is_empty() {
        None
    } else {
        get(&c.locale, &c.calendar, &format!("ds.{}", c.req.date_style))
    }
}

fn style_skeletons(c: &Config) -> (String, String) {
    let r = &c.req;
    let date = if r.date_style.is_empty() { String::new() } else { get(&c.locale, &c.calendar, &format!("ds.{}", r.date_style)).map(skeleton_of).unwrap_or_default() };
    let time = if r.time_style.is_empty() { String::new() } else { get(&c.locale, &c.calendar, &format!("ts.{}{}", r.time_style, style_hour(c))).map(skeleton_of).unwrap_or_default() };
    (date, time)
}

fn skeletons(c: &Config) -> (String, String) {
    if !c.req.date_style.is_empty() || !c.req.time_style.is_empty() {
        return style_skeletons(c);
    }
    let r = &c.req;
    let time = if r.hour.is_empty() && r.minute.is_empty() && r.second.is_empty() && r.day_period.is_empty() && r.zone_name.is_empty() { String::new() } else { time_skeleton(r, &c.hour_cycle, true) };
    (date_skeleton(r, &c.calendar), time)
}

fn interval(c: &Config, date: bool, first: (i128, i64), second: (i128, i64)) -> Option<Vec<Part>> {
    let (dsk, tsk) = skeletons(c);
    let skeleton = if date { dsk } else { tsk };
    if skeleton.is_empty() || c.req.fsd > 0 {
        return None;
    }
    let (ma, mb) = (moment(first.0, first.1), moment(second.0, second.1));
    let (ca, cb) = (calendar_fields(c, &ma), calendar_fields(c, &mb));
    let field = if date {
        if ca.era != cb.era && skeleton.contains('G') {
            'G'
        } else if ca.era != cb.era || ca.year != cb.year {
            'y'
        } else if ca.month_code != cb.month_code {
            'M'
        } else {
            'd'
        }
    } else if skeleton.contains('h') && (ma.hour < 12) != (mb.hour < 12) {
        'a'
    } else if ma.hour != mb.hour {
        'h'
    } else if ma.minute != mb.minute {
        'm'
    } else {
        return None;
    };
    let encoded = get(&c.locale, "gregory", &format!("i.{skeleton}.{field}")).or_else(|| get(&c.locale, "gregory", &format!("i.{}.{field}", collapse(&skeleton)))).filter(|e| *e != "-")?;
    let mut out: Vec<Part> = Vec::new();
    for group in encoded.split(SEP) {
        let mut chars = group.chars();
        let source = chars.next()?.to_digit(10)? as u8;
        let mut plain = c.clone();
        if date && skeleton != "M" {
            if plain.req.month == "2-digit" {
                plain.req.month = "numeric".into();
            }
            if plain.req.day == "2-digit" {
                plain.req.day = "numeric".into();
            }
        }
        let pattern = range_adjust(chars.as_str(), &plain);
        let pattern = match style_date_pattern(c) {
            Some(style) if date => fit(&pattern, exact_date_widths(style), false),
            _ => pattern,
        };
        let (ms, offset) = if source == 2 { second } else { first };
        let zone = Zone { id: &c.zone, offset_ms: offset };
        for mut part in render(c, &pattern, ms, offset, &zone) {
            part.source = source;
            out.push(part);
        }
    }
    Some(out)
}

fn is_time(kind: &str) -> bool {
    matches!(kind, "hour" | "minute" | "second" | "dayPeriod" | "fractionalSecond" | "timeZoneName")
}

fn match_time_widths(pattern: &str, body: &str) -> String {
    let mut widths = std::collections::HashMap::new();
    for token in tokenize(body) {
        if let Token::Field(Field { letter, count }) = token {
            if matches!(letter, 'h' | 'H' | 'K' | 'k' | 'm' | 's') {
                widths.insert(letter, count);
            }
        }
    }
    let mut out = String::new();
    for token in tokenize(pattern) {
        match token {
            Token::Literal(text) => out.push_str(&quote(&text)),
            Token::Field(Field { letter, count }) => out.extend(std::iter::repeat_n(letter, widths.get(&letter).copied().unwrap_or(count))),
        }
    }
    out
}

fn range_adjust(raw: &str, c: &Config) -> String {
    let mut plain = c.clone();
    if plain.req.hour == "2-digit" {
        plain.req.hour = "numeric".into();
    }
    adjust(raw, &plain)
}

fn range_pattern(c: &Config, dsk: &str, tsk: &str) -> String {
    let date = if dsk.is_empty() {
        String::new()
    } else {
        let first = skeleton_pattern(&c.locale, &c.calendar, dsk).unwrap_or_default();
        let sk = skeleton_of(&first);
        let rounded = skeleton_pattern(&c.locale, &c.calendar, &sk).unwrap_or(first);
        match style_date_pattern(c) {
            Some(style) => fit(&rounded, exact_date_widths(style), true),
            None => rounded,
        }
    };
    let time = if tsk.is_empty() {
        String::new()
    } else if !c.req.time_style.is_empty() {
        get(&c.locale, &c.calendar, &format!("ts.{}{}", c.req.time_style, style_hour(c))).unwrap_or("HH:mm:ss").to_string()
    } else {
        let tz = tz_letters(&c.req.zone_name);
        match skeleton_pattern(&c.locale, "gregory", &collapse(tsk)) {
            Some(found) => {
                let base = collapse(tsk.strip_suffix(tz).unwrap_or(tsk));
                match skeleton_pattern(&c.locale, "gregory", &base) {
                    Some(body) => match_time_widths(&found, &body),
                    None => found,
                }
            }
            None => {
                let base = collapse(tsk.strip_suffix(tz).unwrap_or(tsk));
                let body = skeleton_pattern(&c.locale, "gregory", &base).unwrap_or_else(|| base.clone());
                if tz.is_empty() { body } else { format!("{body} {tz}") }
            }
        }
    };
    let raw = match (date.is_empty(), time.is_empty()) {
        (false, false) => {
            let key = if c.req.date_style.is_empty() {
                let class = if dsk.contains("MMMM") { if dsk.contains('E') { "full" } else { "long" } } else if dsk.contains("MMM") { "medium" } else { "short" };
                format!("g.{class}")
            } else {
                format!("gs.{}", c.req.date_style)
            };
            glue(c, &key, &date, &time)
        }
        (false, true) => date,
        _ => time,
    };
    add_fraction(&range_adjust(&raw, c), c)
}

#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Diff {
    Era,
    Year,
    Month,
    Day,
    AmPm,
    Hour,
    Minute,
    Second,
    Millisecond,
}

fn diff_level(diff: Diff) -> u8 {
    match diff {
        Diff::Era => 0,
        Diff::Year => 10,
        Diff::Month => 20,
        Diff::Day => 30,
        Diff::AmPm => 40,
        Diff::Hour => 50,
        Diff::Minute => 60,
        Diff::Second => 70,
        Diff::Millisecond => 80,
    }
}

fn letter_level(letter: char) -> Option<u8> {
    Some(match letter {
        'G' | 'z' | 'O' | 'v' | 'V' | 'Z' | 'X' | 'x' => 0,
        'y' | 'Y' | 'u' | 'U' | 'r' => 10,
        'M' | 'L' | 'Q' | 'q' | 'w' => 20,
        'd' | 'D' | 'F' | 'W' | 'E' | 'e' | 'c' => 30,
        'a' | 'B' => 40,
        'h' | 'H' | 'k' | 'K' => 50,
        'm' => 60,
        's' => 70,
        'S' => 80,
        _ => return None,
    })
}

fn largest_diff(ma: &Moment, mb: &Moment, ca: &Calendrical, cb: &Calendrical) -> Option<Diff> {
    if ca.era != cb.era {
        Some(Diff::Era)
    } else if ca.year != cb.year {
        Some(Diff::Year)
    } else if ca.month_code != cb.month_code {
        Some(Diff::Month)
    } else if ca.day != cb.day || ma.days != mb.days {
        Some(Diff::Day)
    } else if (ma.hour < 12) != (mb.hour < 12) {
        Some(Diff::AmPm)
    } else if ma.hour != mb.hour {
        Some(Diff::Hour)
    } else if ma.minute != mb.minute {
        Some(Diff::Minute)
    } else if ma.second != mb.second {
        Some(Diff::Second)
    } else if ma.millisecond != mb.millisecond {
        Some(Diff::Millisecond)
    } else {
        None
    }
}

fn ignored(pattern: &str, diff: Diff) -> bool {
    let level = diff_level(diff);
    !tokenize(pattern).iter().any(|token| matches!(token, Token::Field(f) if letter_level(f.letter).is_some_and(|l| l >= level)))
}

fn extend_date_skeleton(dsk: &str, diff: Diff) -> String {
    let (has_y, has_m, has_d) = (dsk.contains('y'), dsk.contains('M'), dsk.contains('d'));
    let (mut add_y, mut add_m, mut add_d) = (false, false, false);
    match diff {
        Diff::Day => add_d = !has_d,
        Diff::Month => {
            if !(has_y && has_m) {
                add_m = !has_m;
                add_d = !has_d;
            }
        }
        Diff::Era | Diff::Year => {
            if !has_y {
                add_y = true;
                add_m = !has_m;
                add_d = !has_d;
            }
        }
        _ => {}
    }
    let (era, rest) = match dsk.strip_prefix('G') {
        Some(rest) => ("G", rest),
        None => ("", dsk),
    };
    let weekday_at = rest.find('E').unwrap_or(rest.len());
    let (fields, weekday) = rest.split_at(weekday_at);
    let mut out = String::from(era);
    if add_y {
        out.push('y');
    }
    let year_end = fields.find('y').map_or(0, |i| i + 1);
    out.push_str(&fields[..year_end]);
    if add_m {
        out.push('M');
    }
    out.push_str(&fields[year_end..]);
    if add_d {
        out.push('d');
    }
    out.push_str(weekday);
    out
}

pub fn range(config: &str, first: i128, first_offset: i64, second: i128, second_offset: i64) -> Vec<Part> {
    let c = Config::parse(config);
    let p = pattern(&c);
    let zone_a = Zone { id: &c.zone, offset_ms: first_offset };
    let zone_b = Zone { id: &c.zone, offset_ms: second_offset };
    let (mut dsk, tsk) = skeletons(&c);
    let (ma, mb) = (moment(first, first_offset), moment(second, second_offset));
    let (ca, cb) = (calendar_fields(&c, &ma), calendar_fields(&c, &mb));
    let mut a = render(&c, &p, first, first_offset, &zone_a);
    let diff = match largest_diff(&ma, &mb, &ca, &cb) {
        Some(diff) if !ignored(&p, diff) => diff,
        _ => return a,
    };
    let date_diff = diff <= Diff::Day;
    let one = (first, first_offset);
    let two = (second, second_offset);
    if dsk.is_empty() && date_diff {
        dsk = "yMd".to_string();
    } else if tsk.is_empty() {
        if let Some(parts) = interval(&c, true, one, two) {
            return parts;
        }
    } else if dsk.is_empty() {
        if let Some(parts) = interval(&c, false, one, two) {
            return parts;
        }
    } else if !date_diff {
        let medium = pattern_with(&c, Some("g.medium"));
        let base = render(&c, &medium, first, first_offset, &zone_a);
        let mut time_only = c.clone();
        time_only.req = Request { hour: c.req.hour.clone(), minute: c.req.minute.clone(), second: c.req.second.clone(), day_period: c.req.day_period.clone(), zone_name: c.req.zone_name.clone(), time_style: c.req.time_style.clone(), fsd: c.req.fsd, ..Request::default() };
        let start = base.iter().position(|x| is_time(x.kind));
        let end = base.iter().rposition(|x| is_time(x.kind));
        if let (Some(start), Some(end)) = (start, end) {
            let inner = interval(&time_only, false, one, two).unwrap_or_else(|| {
                let later = render(&c, &medium, second, second_offset, &zone_b);
                let mut parts: Vec<Part> = base[start..=end].iter().cloned().map(|mut x| {
                    x.source = 1;
                    x
                }).collect();
                parts.push(Part { kind: "literal", value: get(&c.locale, "gregory", "rg").unwrap_or(" – ").to_string(), source: 0 });
                parts.extend(later[start..=end].iter().cloned().map(|mut x| {
                    x.source = 2;
                    x
                }));
                parts
            });
            let mut parts: Vec<Part> = base[..start].to_vec();
            parts.extend(inner);
            parts.extend(base[end + 1..].iter().cloned());
            return parts;
        }
    } else if c.req.date_style.is_empty() {
        dsk = extend_date_skeleton(&dsk, diff);
    }
    let mut b = render(&c, &p, second, second_offset, &zone_b);
    if !dsk.is_empty() && !tsk.is_empty() {
        let rp = range_pattern(&c, &dsk, &tsk);
        a = render(&c, &rp, first, first_offset, &zone_a);
        b = render(&c, &rp, second, second_offset, &zone_b);
    } else if tsk.is_empty() && !dsk.is_empty() && !c.req.date_style.is_empty() {
        if let Some(styled) = skeleton_pattern(&c.locale, &c.calendar, &dsk) {
            let styled = match style_date_pattern(&c) {
                Some(style) => fit(&styled, exact_date_widths(style), true),
                None => styled,
            };
            a = render(&c, &styled, first, first_offset, &zone_a);
            b = render(&c, &styled, second, second_offset, &zone_b);
        }
    }
    join(&c, a, b)
}

fn span(parts: &mut [Part], source: u8) {
    let first = parts.iter().position(|p| p.kind != "literal");
    let last = parts.iter().rposition(|p| p.kind != "literal");
    for (i, part) in parts.iter_mut().enumerate() {
        part.source = if first.is_some_and(|f| i >= f) && last.is_some_and(|l| i <= l) { source } else { 0 };
    }
}

fn merge_literals(parts: Vec<Part>) -> Vec<Part> {
    let mut out: Vec<Part> = Vec::new();
    for part in parts {
        if let Some(last) = out.last_mut() {
            if last.kind == "literal" && part.kind == "literal" && last.source == part.source {
                last.value.push_str(&part.value);
                continue;
            }
        }
        out.push(part);
    }
    out
}

fn join(c: &Config, mut a: Vec<Part>, mut b: Vec<Part>) -> Vec<Part> {
    span(&mut a, 1);
    span(&mut b, 2);
    let separator = get(&c.locale, "gregory", "rg").unwrap_or(" – ");
    a.push(Part { kind: "literal", value: separator.to_string(), source: 0 });
    a.extend(b);
    merge_literals(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(parts: &[Part]) -> String {
        parts.iter().map(|p| p.value.as_str()).collect()
    }

    #[test]
    fn tokenizes_quoted_literals() {
        let tokens = tokenize("h 'o''clock' a");
        assert_eq!(tokens.len(), 3);
        assert!(matches!(&tokens[1], Token::Literal(text) if text == " o'clock "));
    }

    #[test]
    fn formats_utc_date() {
        let ms = 946_782_245_678_i128;
        let out = format("loc=en;cal=gregory;year=numeric;month=long;day=numeric", ms, 0);
        assert_eq!(text(&out), "January 2, 2000");
    }
}
