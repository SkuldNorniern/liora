//! ISO 8601 text of dates, times, durations and offsets.
use std::fmt::Write;

use super::arith::{Duration, NS_PER_SECOND, Time};
use super::calendar::Calendar;
use super::iso::Date;
use super::options::ShowCalendar;

pub fn year_text(out: &mut String, year: i64) {
    if (0..=9999).contains(&year) {
        let _ = write!(out, "{year:04}");
    } else {
        let _ = write!(out, "{}{:06}", if year < 0 { '-' } else { '+' }, year.abs());
    }
}

pub fn date_text(date: Date) -> String {
    let mut out = String::with_capacity(10);
    year_text(&mut out, date.year.into());
    let _ = write!(out, "-{:02}-{:02}", date.month, date.day);
    out
}

/// The time as `HH:MM`, or `HH:MM:SS` with `digits` fraction digits (`None`: only as many as needed).
pub fn time_text(time: Time, minutes_only: bool, digits: Option<u8>) -> String {
    let mut out = format!("{:02}:{:02}", time.hour, time.minute);
    if minutes_only {
        return out;
    }
    let _ = write!(out, ":{:02}", time.second);
    let fraction = u32::from(time.millisecond) * 1_000_000 + u32::from(time.microsecond) * 1_000 + u32::from(time.nanosecond);
    push_fraction(&mut out, fraction.into(), digits);
    out
}

fn push_fraction(out: &mut String, fraction: i128, digits: Option<u8>) {
    let text = format!("{fraction:09}");
    match digits {
        None => {
            let trimmed = text.trim_end_matches('0');
            if !trimmed.is_empty() {
                out.push('.');
                out.push_str(trimmed);
            }
        }
        Some(0) => {}
        Some(count) => {
            out.push('.');
            out.push_str(&text[..usize::from(count)]);
        }
    }
}

pub fn calendar_annotation(calendar: Calendar, show: ShowCalendar) -> String {
    match show {
        ShowCalendar::Never => String::new(),
        ShowCalendar::Auto if calendar == Calendar::Iso8601 => String::new(),
        ShowCalendar::Critical => format!("[!u-ca={}]", calendar.id()),
        _ => format!("[u-ca={}]", calendar.id()),
    }
}

/// `±HH:MM`, with `:SS` and a fraction when there are any.
pub fn offset_text(ns: i64, minutes_only: bool) -> String {
    let sign = if ns < 0 { '-' } else { '+' };
    let ns = ns.unsigned_abs();
    let (hours, minutes, seconds, fraction) = (ns / 3_600_000_000_000, ns / 60_000_000_000 % 60, ns / 1_000_000_000 % 60, ns % 1_000_000_000);
    let mut out = format!("{sign}{hours:02}:{minutes:02}");
    if !minutes_only && (seconds != 0 || fraction != 0) {
        let _ = write!(out, ":{seconds:02}");
        push_fraction(&mut out, fraction.into(), None);
    }
    out
}

/// `TemporalDurationToString`; `digits` as for times, `None` for as many as needed.
pub fn duration_text(duration: &Duration, digits: Option<u8>) -> String {
    let sign = duration.sign();
    let mut out = String::new();
    if sign < 0 {
        out.push('-');
    }
    out.push('P');
    for (value, designator) in [(duration.years, 'Y'), (duration.months, 'M'), (duration.weeks, 'W'), (duration.days, 'D')] {
        if value != 0 {
            let _ = write!(out, "{}{designator}", value.abs());
        }
    }
    let mut time = String::new();
    if duration.hours != 0 {
        let _ = write!(time, "{}H", duration.hours.abs());
    }
    if duration.minutes != 0 {
        let _ = write!(time, "{}M", duration.minutes.abs());
    }
    let sub_second_ns = i128::from(duration.milliseconds) * 1_000_000 + duration.microseconds * 1_000 + duration.nanoseconds;
    let total = (i128::from(duration.seconds) * NS_PER_SECOND + sub_second_ns).abs();
    let zero_above = duration.years == 0 && duration.months == 0 && duration.weeks == 0 && duration.days == 0 && duration.hours == 0 && duration.minutes == 0;
    if total != 0 || zero_above || digits.is_some() {
        let mut seconds = (total / NS_PER_SECOND).to_string();
        push_fraction(&mut seconds, total % NS_PER_SECOND, digits);
        let _ = write!(time, "{seconds}S");
    }
    if !time.is_empty() {
        out.push('T');
        out.push_str(&time);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn years_outside_four_digits_are_signed_and_padded() {
        let text = |year| {
            let mut out = String::new();
            year_text(&mut out, year);
            out
        };
        assert_eq!(text(2020), "2020");
        assert_eq!(text(7), "0007");
        assert_eq!(text(-1), "-000001");
        assert_eq!(text(10000), "+010000");
    }

    #[test]
    fn fractions_trim_or_pad() {
        let time = Time { hour: 1, minute: 2, second: 3, millisecond: 450, microsecond: 0, nanosecond: 0 };
        assert_eq!(time_text(time, false, None), "01:02:03.45");
        assert_eq!(time_text(time, false, Some(0)), "01:02:03");
        assert_eq!(time_text(time, false, Some(5)), "01:02:03.45000");
        assert_eq!(time_text(time, true, None), "01:02");
    }
}
