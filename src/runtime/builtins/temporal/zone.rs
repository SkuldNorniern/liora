//! Time zones: fixed offsets, and `UTC`. Zones with rules arrive with time zone data.
use super::cx::{R, Throw, type_error};
use super::parse::{self, Goal};
use crate::runtime::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimeZone {
    Offset(i64),
    Utc,
}

impl TimeZone {
    /// The offset from UTC in nanoseconds at any instant.
    pub fn offset_ns(&self) -> i64 {
        match self {
            TimeZone::Offset(minutes) => minutes * 60_000_000_000,
            TimeZone::Utc => 0,
        }
    }
}

/// `ToTemporalTimeZoneIdentifier` for a string.
pub fn to_time_zone_identifier(value: &Value) -> R<TimeZone> {
    let Value::String(text) = value else { return type_error("time zone must be a string") };
    let text = text.as_str();
    if let Some(minutes) = parse::parse_offset_minutes(text) {
        return Ok(TimeZone::Offset(minutes));
    }
    if text.eq_ignore_ascii_case("utc") {
        return Ok(TimeZone::Utc);
    }
    if let Ok(parsed) = parse::parse_iso_date_time(text, Goal::TimeZone) {
        if let Some(name) = parsed.time_zone {
            return to_time_zone_identifier(&Value::String(name.as_str().into()));
        }
        if parsed.utc {
            return Ok(TimeZone::Utc);
        }
        if let Some(ns) = parsed.offset_ns {
            return Ok(TimeZone::Offset(ns / 60_000_000_000));
        }
    }
    Err(Throw::Range("time zone is not supported yet".into()))
}
