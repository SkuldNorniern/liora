//! The ISO 8601 / RFC 9557 grammars Temporal accepts: date-time strings and duration strings.
use super::arith::{Duration, Time};
use super::cx::{R, range};
use super::iso::Date;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Goal {
    DateTime,
    Date,
    Time,
    YearMonth,
    MonthDay,
    Instant,
    ZonedDateTime,
    TimeZone,
}

#[derive(Clone, Debug, Default)]
pub struct Parsed {
    pub year: Option<i64>,
    pub month: Option<u8>,
    pub day: Option<u8>,
    pub time: Option<Time>,
    pub utc: bool,
    pub offset_ns: Option<i64>,
    pub offset_seconds: bool,
    pub time_zone: Option<String>,
    pub calendar: Option<String>,
}

impl Parsed {
    pub fn date(&self) -> Date {
        Date { year: self.year.unwrap_or(1972) as i32, month: self.month.unwrap_or(1), day: self.day.unwrap_or(1) }
    }
}

struct Scan<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Scan<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn eat(&mut self, byte: u8) -> bool {
        if self.peek() == Some(byte) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn eat_either(&mut self, one: u8, two: u8) -> bool {
        self.eat(one) || self.eat(two)
    }

    fn digits(&mut self, count: usize) -> Option<i64> {
        let slice = self.bytes.get(self.at..self.at + count)?;
        if !slice.iter().all(u8::is_ascii_digit) {
            return None;
        }
        self.at += count;
        Some(slice.iter().fold(0, |sum, digit| sum * 10 + i64::from(digit - b'0')))
    }

    fn done(&self) -> bool {
        self.at == self.bytes.len()
    }

    fn sign(&mut self) -> Option<i64> {
        if self.eat(b'+') {
            return Some(1);
        }
        if self.eat(b'-') {
            return Some(-1);
        }
        None
    }
}

fn year(scan: &mut Scan) -> Option<i64> {
    let start = scan.at;
    if let Some(sign) = scan.sign() {
        let value = scan.digits(6)?;
        if sign < 0 && value == 0 {
            scan.at = start;
            return None;
        }
        return Some(sign * value);
    }
    scan.digits(4)
}

fn month_day_parts(scan: &mut Scan, dash: bool) -> Option<(u8, u8)> {
    let month = scan.digits(2)?;
    if dash && !scan.eat(b'-') {
        return None;
    }
    let day = scan.digits(2)?;
    ((1..=12).contains(&month) && (1..=31).contains(&day)).then_some((month as u8, day as u8))
}

fn date(scan: &mut Scan, parsed: &mut Parsed) -> Option<()> {
    let year = year(scan)?;
    let extended = scan.eat(b'-');
    let (month, day) = month_day_parts(scan, extended)?;
    if !Date::is_valid(year, month.into(), day.into()) {
        return None;
    }
    parsed.year = Some(year);
    parsed.month = Some(month);
    parsed.day = Some(day);
    Some(())
}

fn fraction(scan: &mut Scan) -> Option<[i64; 3]> {
    if !scan.eat_either(b'.', b',') {
        return Some([0; 3]);
    }
    let start = scan.at;
    while scan.peek().is_some_and(|byte| byte.is_ascii_digit()) {
        scan.at += 1;
    }
    let digits = &scan.bytes[start..scan.at];
    if digits.is_empty() || digits.len() > 9 {
        return None;
    }
    let mut padded = [b'0'; 9];
    padded[..digits.len()].copy_from_slice(digits);
    let value = |range: std::ops::Range<usize>| padded[range].iter().fold(0, |sum, digit| sum * 10 + i64::from(digit - b'0'));
    Some([value(0..3), value(3..6), value(6..9)])
}

fn time(scan: &mut Scan) -> Option<Time> {
    let hour = scan.digits(2)?;
    let mut minute = 0;
    let mut second = 0;
    let mut parts = [0; 3];
    let extended = scan.peek() == Some(b':');
    if extended {
        scan.at += 1;
        minute = scan.digits(2)?;
        if scan.eat(b':') {
            second = scan.digits(2)?;
            parts = fraction(scan)?;
        }
    } else if scan.peek().is_some_and(|byte| byte.is_ascii_digit()) {
        minute = scan.digits(2)?;
        if scan.peek().is_some_and(|byte| byte.is_ascii_digit()) {
            second = scan.digits(2)?;
            parts = fraction(scan)?;
        }
    }
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    Some(Time::from_parts([hour, minute, second.min(59), parts[0], parts[1], parts[2]]))
}

/// `±HH`, `±HH:MM`, `±HHMM`, and with seconds and a fraction when `sub_minute`.
fn offset(scan: &mut Scan, sub_minute: bool) -> Option<i64> {
    let sign = scan.sign()?;
    let hour = scan.digits(2)?;
    let mut total = hour * 3_600_000_000_000;
    if hour > 23 {
        return None;
    }
    let extended = scan.peek() == Some(b':');
    if extended {
        scan.at += 1;
    }
    if extended || scan.peek().is_some_and(|byte| byte.is_ascii_digit()) {
        let minute = scan.digits(2)?;
        if minute > 59 {
            return None;
        }
        total += minute * 60_000_000_000;
        let has_seconds = if extended { scan.peek() == Some(b':') } else { scan.peek().is_some_and(|byte| byte.is_ascii_digit()) };
        if has_seconds {
            if !sub_minute {
                return None;
            }
            if extended {
                scan.at += 1;
            }
            let second = scan.digits(2)?;
            if second > 59 {
                return None;
            }
            total += second * 1_000_000_000;
            let parts = fraction(scan)?;
            total += parts[0] * 1_000_000 + parts[1] * 1_000 + parts[2];
        }
    }
    Some(sign * total)
}

fn is_key_start(byte: u8) -> bool {
    byte.is_ascii_lowercase() || byte == b'_'
}

fn annotation_value_ok(value: &[u8]) -> bool {
    !value.is_empty() && value.split(|byte| *byte == b'-').all(|part| !part.is_empty() && part.iter().all(u8::is_ascii_alphanumeric))
}

pub fn time_zone_name_ok(name: &[u8]) -> bool {
    !name.is_empty()
        && name.split(|byte| *byte == b'/').all(|part| {
            (1..=14).contains(&part.len())
                && (part[0].is_ascii_alphabetic() || part[0] == b'.' || part[0] == b'_')
                && part.iter().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'+'))
                && part != b"."
                && part != b".."
        })
}

/// The annotations after the time: an optional time zone, then `key=value` pairs.
fn annotations(scan: &mut Scan, parsed: &mut Parsed) -> Option<()> {
    let mut calendars = 0;
    let mut critical_calendar = false;
    let mut first = true;
    while scan.peek() == Some(b'[') {
        scan.at += 1;
        let critical = scan.eat(b'!');
        let close = scan.bytes[scan.at..].iter().position(|byte| *byte == b']')? + scan.at;
        let content = &scan.bytes[scan.at..close];
        scan.at = close + 1;
        if let Some(equals) = content.iter().position(|byte| *byte == b'=') {
            let (key, value) = (&content[..equals], &content[equals + 1..]);
            if key.is_empty() || !is_key_start(key[0]) || !key.iter().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')) || !annotation_value_ok(value) {
                return None;
            }
            if key == b"u-ca" {
                calendars += 1;
                critical_calendar |= critical;
                if parsed.calendar.is_none() {
                    parsed.calendar = Some(String::from_utf8_lossy(value).into_owned());
                }
            } else if critical {
                return None;
            }
        } else {
            if !first || parsed.time_zone.is_some() {
                return None;
            }
            let mut inner = Scan { bytes: content, at: 0 };
            if matches!(content.first(), Some(b'+' | b'-')) {
                offset(&mut inner, false)?;
                if !inner.done() {
                    return None;
                }
            } else if !time_zone_name_ok(content) {
                return None;
            }
            parsed.time_zone = Some(String::from_utf8_lossy(content).into_owned());
        }
        first = false;
    }
    if calendars > 1 && critical_calendar {
        return None;
    }
    Some(())
}

fn date_time_form(scan: &mut Scan, require_time: bool, sub_minute_offset: bool) -> Option<Parsed> {
    let mut parsed = Parsed::default();
    date(scan, &mut parsed)?;
    if scan.eat_either(b'T', b't') || scan.eat(b' ') {
        parsed.time = Some(time(scan)?);
        if scan.eat_either(b'Z', b'z') {
            parsed.utc = true;
        } else if matches!(scan.peek(), Some(b'+' | b'-')) {
            let start = scan.at;
            parsed.offset_ns = Some(offset(scan, sub_minute_offset)?);
            parsed.offset_seconds = scan.bytes[start..scan.at].iter().filter(|byte| byte.is_ascii_digit()).count() > 4;
        }
    } else if require_time {
        return None;
    }
    annotations(scan, &mut parsed)?;
    Some(parsed)
}

fn ends(scan: Scan, parsed: Parsed) -> Option<Parsed> {
    scan.done().then_some(parsed)
}

fn year_month_form(scan: &mut Scan) -> Option<Parsed> {
    let mut parsed = Parsed::default();
    let year = year(scan)?;
    scan.eat(b'-');
    let month = scan.digits(2)?;
    if !(1..=12).contains(&month) {
        return None;
    }
    parsed.year = Some(year);
    parsed.month = Some(month as u8);
    annotations(scan, &mut parsed)?;
    Some(parsed)
}

fn month_day_form(scan: &mut Scan) -> Option<Parsed> {
    let mut parsed = Parsed::default();
    let dashes = scan.bytes[scan.at..].starts_with(b"--");
    if dashes {
        scan.at += 2;
    }
    let extended = scan.bytes.get(scan.at + 2) == Some(&b'-');
    let (month, day) = month_day_parts(scan, extended)?;
    if !Date::is_valid(1972, month.into(), day.into()) {
        return None;
    }
    parsed.month = Some(month);
    parsed.day = Some(day);
    annotations(scan, &mut parsed)?;
    Some(parsed)
}

fn time_form(text: &str) -> Option<Parsed> {
    let mut scan = Scan { bytes: text.as_bytes(), at: 0 };
    let mut parsed = Parsed::default();
    let prefixed = scan.eat_either(b'T', b't');
    let start = scan.at;
    parsed.time = Some(time(&mut scan)?);
    if scan.eat_either(b'Z', b'z') {
        parsed.utc = true;
    } else if matches!(scan.peek(), Some(b'+' | b'-')) {
        let from = scan.at;
        parsed.offset_ns = Some(offset(&mut scan, true)?);
        parsed.offset_seconds = scan.bytes[from..scan.at].iter().filter(|byte| byte.is_ascii_digit()).count() > 4;
    }
    if !prefixed {
        let whole = &text.as_bytes()[start..scan.at];
        let mut ambiguous = Scan { bytes: whole, at: 0 };
        if year_month_form(&mut ambiguous).is_some_and(|_| ambiguous.done()) {
            return None;
        }
        let mut ambiguous = Scan { bytes: whole, at: 0 };
        if month_day_form(&mut ambiguous).is_some_and(|_| ambiguous.done()) {
            return None;
        }
    }
    annotations(&mut scan, &mut parsed)?;
    ends(scan, parsed)
}

/// `ParseISODateTime`: the fields of `text` read by the grammar of `goal`.
pub fn parse_iso_date_time(text: &str, goal: Goal) -> R<Parsed> {
    let fresh = || Scan { bytes: text.as_bytes(), at: 0 };
    let sub_minute = !matches!(goal, Goal::TimeZone);
    let whole = |form: fn(&mut Scan) -> Option<Parsed>| {
        let mut scan = fresh();
        let parsed = form(&mut scan)?;
        scan.done().then_some(parsed)
    };
    let full = |require_time: bool| {
        let mut scan = fresh();
        let parsed = date_time_form(&mut scan, require_time, sub_minute)?;
        scan.done().then_some(parsed)
    };
    let parsed = match goal {
        Goal::DateTime | Goal::Date => full(false),
        Goal::ZonedDateTime => full(false),
        Goal::Instant | Goal::TimeZone => full(true),
        Goal::YearMonth => full(false).or_else(|| whole(year_month_form)),
        Goal::MonthDay => full(false).or_else(|| whole(month_day_form)),
        Goal::Time => time_form(text).or_else(|| full(true)),
    };
    let Some(parsed) = parsed else { return range("invalid ISO 8601 string") };
    match goal {
        Goal::Instant if !parsed.utc && parsed.offset_ns.is_none() => return range("instant string needs an offset"),
        Goal::ZonedDateTime if parsed.time_zone.is_none() => return range("zoned date-time string needs a time zone"),
        Goal::Instant | Goal::ZonedDateTime | Goal::TimeZone => {}
        _ if parsed.utc => return range("Z designator is not allowed here"),
        _ => {}
    }
    if let (Some(year), Some(month), Some(day)) = (parsed.year, parsed.month, parsed.day)
        && !Date::is_valid(year, month.into(), day.into())
    {
        return range("invalid date");
    }
    Ok(parsed)
}

/// `ParseTemporalDurationString`.
pub fn parse_duration(text: &str) -> R<Duration> {
    let bad = || range("invalid duration string");
    let mut scan = Scan { bytes: text.as_bytes(), at: 0 };
    let sign = scan.sign().unwrap_or(1);
    if !scan.eat_either(b'P', b'p') {
        return bad();
    }
    let mut fields = [0i128; 10];
    let mut in_time = false;
    let mut any = false;
    let mut last_rank: i32 = -1;
    let mut fractional_done = false;
    let mut time_unit_seen = false;
    while !scan.done() {
        if scan.eat_either(b'T', b't') {
            if in_time || scan.done() {
                return bad();
            }
            in_time = true;
            continue;
        }
        if fractional_done {
            return bad();
        }
        let start = scan.at;
        while scan.peek().is_some_and(|byte| byte.is_ascii_digit()) {
            scan.at += 1;
        }
        if start == scan.at {
            return bad();
        }
        let whole: i128 = match scan.bytes[start..scan.at].iter().try_fold(0i128, |sum, digit| sum.checked_mul(10)?.checked_add(i128::from(digit - b'0'))) {
            Some(value) if value < 1 << 100 => value,
            _ => return range("duration value is out of range"),
        };
        let mut fraction_ns = None;
        if matches!(scan.peek(), Some(b'.' | b',')) {
            scan.at += 1;
            let digits_start = scan.at;
            while scan.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                scan.at += 1;
            }
            let digits = &scan.bytes[digits_start..scan.at];
            if digits.is_empty() || digits.len() > 9 {
                return bad();
            }
            let mut padded = [b'0'; 9];
            padded[..digits.len()].copy_from_slice(digits);
            fraction_ns = Some(padded.iter().fold(0i128, |sum, digit| sum * 10 + i128::from(digit - b'0')));
        }
        let Some(designator) = scan.peek() else { return bad() };
        scan.at += 1;
        let (index, rank) = match (in_time, designator.to_ascii_uppercase()) {
            (false, b'Y') => (0, 0),
            (false, b'M') => (1, 1),
            (false, b'W') => (2, 2),
            (false, b'D') => (3, 3),
            (true, b'H') => (4, 4),
            (true, b'M') => (5, 5),
            (true, b'S') => (6, 6),
            _ => return bad(),
        };
        if rank <= last_rank || fraction_ns.is_some() && !in_time {
            return bad();
        }
        last_rank = rank;
        fields[index] = whole;
        any = true;
        time_unit_seen |= in_time;
        if let Some(fraction) = fraction_ns {
            fractional_done = true;
            match index {
                4 => {
                    let ns = fraction * 3_600;
                    fields[5] = ns / 60_000_000_000;
                    fields[6] = ns / 1_000_000_000 % 60;
                    fields[7] = ns / 1_000_000 % 1_000;
                    fields[8] = ns / 1_000 % 1_000;
                    fields[9] = ns % 1_000;
                }
                5 => {
                    let ns = fraction * 60;
                    fields[6] = ns / 1_000_000_000;
                    fields[7] = ns / 1_000_000 % 1_000;
                    fields[8] = ns / 1_000 % 1_000;
                    fields[9] = ns % 1_000;
                }
                _ => {
                    fields[7] = fraction / 1_000_000;
                    fields[8] = fraction / 1_000 % 1_000;
                    fields[9] = fraction % 1_000;
                }
            }
        }
    }
    let _ = time_unit_seen;
    if !any {
        return bad();
    }
    fields.iter_mut().for_each(|value| *value *= sign as i128);
    Duration::new(fields)
}

/// The `±HH:MM` of a time zone identifier or offset string, in minutes, when `text` is exactly that.
pub fn parse_offset_minutes(text: &str) -> Option<i64> {
    let mut scan = Scan { bytes: text.as_bytes(), at: 0 };
    let ns = offset(&mut scan, false)?;
    scan.done().then_some(ns / 60_000_000_000)
}

/// An offset string of up to sub-minute precision, in nanoseconds.
pub fn parse_offset_ns(text: &str) -> Option<i64> {
    let mut scan = Scan { bytes: text.as_bytes(), at: 0 };
    let ns = offset(&mut scan, true)?;
    scan.done().then_some(ns)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_time_fields() {
        let parsed = parse_iso_date_time("2020-02-29T12:30:45.123456789+01:00[u-ca=iso8601]", Goal::DateTime).ok().unwrap();
        assert_eq!((parsed.year, parsed.month, parsed.day), (Some(2020), Some(2), Some(29)));
        let time = parsed.time.unwrap();
        assert_eq!((time.hour, time.minute, time.second, time.millisecond, time.microsecond, time.nanosecond), (12, 30, 45, 123, 456, 789));
        assert_eq!(parsed.offset_ns, Some(3_600_000_000_000));
        assert_eq!(parsed.calendar.as_deref(), Some("iso8601"));
    }

    #[test]
    fn rejected_strings() {
        for text in [
            "1976-11-18T15:23:30.12\u{2212}02:00",
            "\u{2212}009999-11-18",
            "-000000-01-01",
            "2020-02-30",
            "2020-01-01T24:00",
            "2020-01-01Z",
            "2020-01-01[!foo=bar]",
            "2020-01-01[u-ca=iso8601][!u-ca=iso8601]",
        ] {
            assert!(parse_iso_date_time(text, Goal::DateTime).is_err(), "{text}");
        }
    }

    #[test]
    fn unknown_annotations_are_ignored() {
        assert!(parse_iso_date_time("2000-05-02T15:23[foo=bar][_foo-bar0=Ignore-This-999999999999]", Goal::DateTime).is_ok());
        assert!(parse_iso_date_time("2000-05-02T15:23[UTC][foo=bar][u-ca=iso8601]", Goal::DateTime).is_ok());
    }

    #[test]
    fn instants_need_an_offset() {
        assert!(parse_iso_date_time("2020-01-01T00:00Z", Goal::Instant).is_ok());
        assert!(parse_iso_date_time("2020-01-01T00:00", Goal::Instant).is_err());
    }

    #[test]
    fn durations() {
        let duration = parse_duration("-P1Y2M3W4DT5H6M7.008009010S").ok().unwrap();
        assert_eq!((duration.years, duration.months, duration.weeks, duration.days), (-1, -2, -3, -4));
        assert_eq!((duration.hours, duration.minutes, duration.seconds), (-5, -6, -7));
        assert_eq!((duration.milliseconds, duration.microseconds, duration.nanoseconds), (-8, -9, -10));
        assert!(parse_duration("P").is_err());
        assert!(parse_duration("PT1H1").is_err());
        assert!(parse_duration("P1.5Y").is_err());
    }

    #[test]
    fn offset_records_whether_it_names_seconds() {
        let zoned = |text: &str| parse_iso_date_time(text, Goal::ZonedDateTime).expect("parses");
        assert!(!zoned("1970-01-01T12:00-00:45[Africa/Monrovia]").offset_seconds);
        assert!(zoned("1970-01-01T12:00-00:45:00[Africa/Monrovia]").offset_seconds);
        assert!(!zoned("1970-01-01T12:00-0045[Africa/Monrovia]").offset_seconds);
    }

    #[test]
    fn time_zone_offsets() {
        assert_eq!(parse_offset_minutes("+05:30"), Some(330));
        assert_eq!(parse_offset_minutes("-0800"), Some(-480));
        assert_eq!(parse_offset_minutes("+05:30:15"), None);
    }
}
