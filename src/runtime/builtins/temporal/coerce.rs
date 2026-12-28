//! The conversions to Temporal types that several types share: property bags, strings, calendars.
use super::arith::{MIDNIGHT, Time};
use super::calendar::{Calendar, Fields};
use super::cx::{Cx, R, range, type_error};
use super::iso::{Date, Overflow, datetime_within_limits};
use super::options::{Opts, narrow, to_integer_with_truncation, to_positive_integer_with_truncation};
use super::parse::{self, Goal, Parsed};
use super::{Record, record};
use crate::runtime::Value;

pub fn is_object(value: &Value) -> bool {
    !value.is_primitive()
}

fn text_of(value: &Value) -> Option<&str> {
    match value {
        Value::String(text) => Some(text.as_str()),
        _ => None,
    }
}

/// `ParseTemporalCalendarString`.
pub fn parse_calendar_string(text: &str) -> R<Calendar> {
    let is_name = (3..=8).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_alphanumeric()) || text.contains('-') && text.split('-').all(|part| (3..=8).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_alphanumeric()));
    if is_name && !text.bytes().all(|byte| byte.is_ascii_digit()) && !looks_like_date(text) {
        return Calendar::canonical(text);
    }
    for goal in [Goal::DateTime, Goal::Instant, Goal::Time, Goal::MonthDay, Goal::YearMonth] {
        if let Ok(parsed) = parse::parse_iso_date_time(text, goal) {
            return match parsed.calendar {
                Some(id) => Calendar::canonical(&id),
                None => Ok(Calendar::Iso8601),
            };
        }
    }
    range("invalid calendar string")
}

fn looks_like_date(text: &str) -> bool {
    parse::parse_iso_date_time(text, Goal::DateTime).is_ok() || parse::parse_iso_date_time(text, Goal::Time).is_ok() || parse::parse_iso_date_time(text, Goal::YearMonth).is_ok() || parse::parse_iso_date_time(text, Goal::MonthDay).is_ok()
}

pub fn calendar_of_record(record: &Record) -> Option<Calendar> {
    match record {
        Record::Date(_, calendar) | Record::DateTime(_, _, calendar) | Record::YearMonth(_, calendar) | Record::MonthDay(_, calendar) | Record::Zoned(_, _, calendar) => Some(*calendar),
        _ => None,
    }
}

/// `ToTemporalCalendarIdentifier`.
pub fn to_calendar_identifier(cx: &Cx, value: &Value) -> R<Calendar> {
    to_calendar_identifier_deferred(cx, value)
}

fn to_calendar_identifier_deferred(cx: &Cx, value: &Value) -> R<Calendar> {
    if let Some(calendar) = record(cx.heap(), value).as_ref().and_then(calendar_of_record) {
        return Ok(calendar);
    }
    match text_of(value) {
        Some(text) => parse_calendar_string(text),
        None => type_error("calendar must be a string"),
    }
}

/// `GetTemporalCalendarIdentifierWithISODefault`.
pub async fn calendar_with_iso_default(cx: &Cx, item: &Value) -> R<Calendar> {
    if let Some(calendar) = record(cx.heap(), item).as_ref().and_then(calendar_of_record) {
        return Ok(calendar);
    }
    let calendar = cx.get(item, "calendar").await;
    if matches!(calendar, Value::Undefined) {
        return Ok(Calendar::Iso8601);
    }
    to_calendar_identifier_deferred(cx, &calendar)
}

/// `ToMonthCode`.
pub async fn to_month_code(cx: &Cx, value: Value) -> R<String> {
    let primitive = cx.to_primitive(value, Some(true)).await?;
    let Value::String(code) = primitive else { return type_error("monthCode must be a string") };
    let bytes = code.as_str().as_bytes();
    let syntax = (bytes.len() == 3 || bytes.len() == 4 && bytes[3] == b'L') && bytes[0] == b'M' && bytes[1].is_ascii_digit() && bytes[2].is_ascii_digit() && &bytes[1..3] != b"00";
    if !syntax {
        return range("invalid monthCode");
    }
    Ok(code.as_str().to_string())
}

async fn to_offset_string(cx: &Cx, value: Value) -> R<String> {
    let primitive = cx.to_primitive(value, Some(true)).await?;
    let Value::String(text) = primitive else { return type_error("offset must be a string") };
    if parse::parse_offset_ns(text.as_str()).is_none() {
        return range("invalid offset");
    }
    Ok(text.as_str().to_string())
}

/// `PrepareCalendarFields`: reads `names` (sorted) from `bag`; the `required` ones must be there unless `partial`.
pub async fn prepare_calendar_fields(cx: &Cx, bag: &Value, names: &[&str], required: &[&str], partial: bool) -> R<Fields> {
    let mut fields = Fields::default();
    let mut any = false;
    for name in names {
        let value = cx.get(bag, name).await;
        if matches!(value, Value::Undefined) {
            if !partial && required.contains(name) {
                return type_error("required field is missing");
            }
            continue;
        }
        any = true;
        match *name {
            "day" => fields.day = Some(narrow(to_positive_integer_with_truncation(cx, value).await?)),
            "month" => fields.month = Some(narrow(to_positive_integer_with_truncation(cx, value).await?)),
            "monthCode" => fields.month_code = Some(to_month_code(cx, value).await?),
            "year" => fields.year = Some(narrow(to_integer_with_truncation(cx, value).await?)),
            "era" => fields.era = Some(cx.to_string(value).await?),
            "eraYear" => fields.era_year = Some(narrow(to_integer_with_truncation(cx, value).await?)),
            "hour" => fields.time[0] = Some(narrow(to_integer_with_truncation(cx, value).await?)),
            "minute" => fields.time[1] = Some(narrow(to_integer_with_truncation(cx, value).await?)),
            "second" => fields.time[2] = Some(narrow(to_integer_with_truncation(cx, value).await?)),
            "millisecond" => fields.time[3] = Some(narrow(to_integer_with_truncation(cx, value).await?)),
            "microsecond" => fields.time[4] = Some(narrow(to_integer_with_truncation(cx, value).await?)),
            "nanosecond" => fields.time[5] = Some(narrow(to_integer_with_truncation(cx, value).await?)),
            "offset" => fields.offset = Some(to_offset_string(cx, value).await?),
            "timeZone" => {
                let zone = super::zone::to_time_zone_identifier(cx.heap(), &value)?;
                fields.time_zone = Some(zone.id());
            }
            _ => {}
        }
    }
    if partial && !any {
        return type_error("at least one field is required");
    }
    Ok(fields)
}

/// `IsPartialTemporalObject`.
pub async fn is_partial_temporal_object(cx: &Cx, value: &Value) -> R<bool> {
    if !is_object(value) || record(cx.heap(), value).is_some() {
        return Ok(false);
    }
    if !matches!(cx.get(value, "calendar").await, Value::Undefined) {
        return Ok(false);
    }
    Ok(matches!(cx.get(value, "timeZone").await, Value::Undefined))
}

pub fn time_from_fields(fields: &Fields, overflow: Overflow) -> R<Time> {
    let parts = [0, 1, 2, 3, 4, 5].map(|index| fields.time[index].unwrap_or(0));
    Time::regulate(parts, overflow == Overflow::Reject)
}

/// `ToTemporalTimeRecord`: the six time fields of a bag, read in alphabetical order.
pub async fn read_time_record(cx: &Cx, item: &Value, partial: bool) -> R<[Option<i64>; 6]> {
    let mut out = [None; 6];
    let mut any = false;
    for (name, slot) in [("hour", 0), ("microsecond", 4), ("millisecond", 3), ("minute", 1), ("nanosecond", 5), ("second", 2)] {
        let value = cx.get(item, name).await;
        if !matches!(value, Value::Undefined) {
            out[slot] = Some(narrow(to_integer_with_truncation(cx, value).await?));
            any = true;
        }
    }
    if !any {
        return type_error("at least one time field is required");
    }
    let _ = partial;
    Ok(out)
}

fn parsed_calendar(parsed: &Parsed) -> R<Calendar> {
    match &parsed.calendar {
        Some(id) => Calendar::parse(id),
        None => Ok(Calendar::Iso8601),
    }
}

/// `ToTemporalDate`.
pub async fn to_temporal_date(cx: &Cx, item: Value, options: Value) -> R<(Date, Calendar)> {
    if is_object(&item) {
        match record(cx.heap(), &item) {
            Some(Record::Date(date, calendar)) => {
                Opts::of(options)?.overflow(cx).await?;
                return Ok((date, calendar));
            }
            Some(Record::DateTime(date, _, calendar)) => {
                Opts::of(options)?.overflow(cx).await?;
                return Ok((date, calendar));
            }
            Some(Record::Zoned(ns, zone, calendar)) => {
                let (date, _) = super::zoned::date_time_for(&zone, ns);
                Opts::of(options)?.overflow(cx).await?;
                return Ok((date, calendar));
            }
            _ => {}
        }
        let calendar = calendar_with_iso_default(cx, &item).await?;
        let fields = prepare_calendar_fields(cx, &item, calendar.field_names(super::calendar::Kind::Date), &[], false).await?;
        let overflow = Opts::of(options)?.overflow(cx).await?;
        return Ok((calendar.date_from_fields(&fields, overflow)?, calendar));
    }
    let Value::String(text) = &item else { return type_error("date must be an object or a string") };
    let parsed = parse::parse_iso_date_time(text.as_str(), Goal::Date)?;
    let calendar = parsed_calendar(&parsed)?;
    Opts::of(options)?.overflow(cx).await?;
    let date = parsed.date();
    if !date.within_limits() {
        return range("date is outside the supported range");
    }
    Ok((date, calendar))
}

/// `ToTemporalTime`.
pub async fn to_temporal_time(cx: &Cx, item: Value, options: Value) -> R<Time> {
    if is_object(&item) {
        match record(cx.heap(), &item) {
            Some(Record::Time(time)) | Some(Record::DateTime(_, time, _)) => {
                Opts::of(options)?.overflow(cx).await?;
                return Ok(time);
            }
            Some(Record::Zoned(ns, zone, _)) => {
                let (_, time) = super::zoned::date_time_for(&zone, ns);
                Opts::of(options)?.overflow(cx).await?;
                return Ok(time);
            }
            _ => {}
        }
        let parts = read_time_record(cx, &item, false).await?;
        let overflow = Opts::of(options)?.overflow(cx).await?;
        let fields = Fields { time: parts, ..Fields::default() };
        return time_from_fields(&fields, overflow);
    }
    let Value::String(text) = &item else { return type_error("time must be an object or a string") };
    let parsed = parse::parse_iso_date_time(text.as_str(), Goal::Time)?;
    Opts::of(options)?.overflow(cx).await?;
    Ok(parsed.time.unwrap_or(MIDNIGHT))
}

/// `ToTemporalDateTime`.
pub async fn to_temporal_date_time(cx: &Cx, item: Value, options: Value) -> R<(Date, Time, Calendar)> {
    if is_object(&item) {
        match record(cx.heap(), &item) {
            Some(Record::DateTime(date, time, calendar)) => {
                Opts::of(options)?.overflow(cx).await?;
                return Ok((date, time, calendar));
            }
            Some(Record::Date(date, calendar)) => {
                Opts::of(options)?.overflow(cx).await?;
                return Ok((date, MIDNIGHT, calendar));
            }
            Some(Record::Zoned(ns, zone, calendar)) => {
                let (date, time) = super::zoned::date_time_for(&zone, ns);
                Opts::of(options)?.overflow(cx).await?;
                return Ok((date, time, calendar));
            }
            _ => {}
        }
        let calendar = calendar_with_iso_default(cx, &item).await?;
        let names = calendar.names_with(super::calendar::Kind::Date, &["hour", "microsecond", "millisecond", "minute", "nanosecond", "second"]);
        let fields = prepare_calendar_fields(cx, &item, &names, &[], false).await?;
        let overflow = Opts::of(options)?.overflow(cx).await?;
        let date = calendar.date_from_fields(&fields, overflow)?;
        let time = time_from_fields(&fields, overflow)?;
        if !datetime_within_limits(date, time) {
            return range("date-time is outside the supported range");
        }
        return Ok((date, time, calendar));
    }
    let Value::String(text) = &item else { return type_error("date-time must be an object or a string") };
    let parsed = parse::parse_iso_date_time(text.as_str(), Goal::DateTime)?;
    let calendar = parsed_calendar(&parsed)?;
    Opts::of(options)?.overflow(cx).await?;
    let (date, time) = (parsed.date(), parsed.time.unwrap_or(MIDNIGHT));
    if !datetime_within_limits(date, time) {
        return range("date-time is outside the supported range");
    }
    Ok((date, time, calendar))
}
