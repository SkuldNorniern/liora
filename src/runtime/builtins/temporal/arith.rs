//! Clock times, durations and the units they are counted in. Nanoseconds are `i128`.
use super::cx::{R, range};
use super::iso::NS_PER_DAY;

pub const NS_PER_SECOND: i128 = 1_000_000_000;
pub const MAX_TIME_DURATION: i128 = 9_007_199_254_740_992 * NS_PER_SECOND - 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Time {
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub millisecond: u16,
    pub microsecond: u16,
    pub nanosecond: u16,
}

pub const MIDNIGHT: Time = Time { hour: 0, minute: 0, second: 0, millisecond: 0, microsecond: 0, nanosecond: 0 };
pub const NOON: Time = Time { hour: 12, ..MIDNIGHT };

impl Time {
    pub fn as_ns(self) -> i128 {
        ((i128::from(self.hour) * 60 + i128::from(self.minute)) * 60 + i128::from(self.second)) * NS_PER_SECOND
            + i128::from(self.millisecond) * 1_000_000
            + i128::from(self.microsecond) * 1_000
            + i128::from(self.nanosecond)
    }

    /// `ns` is within one day.
    pub fn from_ns(ns: i128) -> Time {
        let second_ns = ns.rem_euclid(NS_PER_SECOND);
        let seconds = ns.div_euclid(NS_PER_SECOND);
        Time {
            hour: (seconds / 3600) as u8,
            minute: (seconds / 60 % 60) as u8,
            second: (seconds % 60) as u8,
            millisecond: (second_ns / 1_000_000) as u16,
            microsecond: (second_ns / 1_000 % 1_000) as u16,
            nanosecond: (second_ns % 1_000) as u16,
        }
    }

    pub fn is_valid(hour: i64, minute: i64, second: i64, ms: i64, us: i64, ns: i64) -> bool {
        (0..24).contains(&hour) && (0..60).contains(&minute) && (0..60).contains(&second) && (0..1000).contains(&ms) && (0..1000).contains(&us) && (0..1000).contains(&ns)
    }

    pub fn from_parts(parts: [i64; 6]) -> Time {
        Time { hour: parts[0] as u8, minute: parts[1] as u8, second: parts[2] as u8, millisecond: parts[3] as u16, microsecond: parts[4] as u16, nanosecond: parts[5] as u16 }
    }

    /// `RegulateTime`.
    pub fn regulate(parts: [i64; 6], reject: bool) -> R<Time> {
        if reject {
            if !Time::is_valid(parts[0], parts[1], parts[2], parts[3], parts[4], parts[5]) {
                return range("time is not valid");
            }
            return Ok(Time::from_parts(parts));
        }
        let limits = [23, 59, 59, 999, 999, 999];
        let mut out = [0; 6];
        for index in 0..6 {
            out[index] = parts[index].clamp(0, limits[index]);
        }
        Ok(Time::from_parts(out))
    }

    /// `BalanceTime`: the days carried and the time left, from a count of nanoseconds.
    pub fn balance(ns: i128) -> (i128, Time) {
        (ns.div_euclid(NS_PER_DAY), Time::from_ns(ns.rem_euclid(NS_PER_DAY)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Unit {
    Year,
    Month,
    Week,
    Day,
    Hour,
    Minute,
    Second,
    Millisecond,
    Microsecond,
    Nanosecond,
}

pub const UNITS: [Unit; 10] = [Unit::Year, Unit::Month, Unit::Week, Unit::Day, Unit::Hour, Unit::Minute, Unit::Second, Unit::Millisecond, Unit::Microsecond, Unit::Nanosecond];

impl Unit {
    pub fn singular(self) -> &'static str {
        ["year", "month", "week", "day", "hour", "minute", "second", "millisecond", "microsecond", "nanosecond"][self as usize]
    }

    pub fn parse(text: &str) -> Option<Unit> {
        let singular = text.strip_suffix('s').unwrap_or(text);
        UNITS.iter().copied().find(|unit| unit.singular() == singular && (singular.len() == text.len() || text.len() == singular.len() + 1))
    }

    pub fn is_calendar(self) -> bool {
        self <= Unit::Week
    }

    pub fn is_date(self) -> bool {
        self <= Unit::Day
    }

    pub fn is_time(self) -> bool {
        self > Unit::Day
    }

    /// Nanoseconds in one; days count as 24 hours.
    pub fn ns(self) -> i128 {
        match self {
            Unit::Day => NS_PER_DAY,
            Unit::Hour => 3_600 * NS_PER_SECOND,
            Unit::Minute => 60 * NS_PER_SECOND,
            Unit::Second => NS_PER_SECOND,
            Unit::Millisecond => 1_000_000,
            Unit::Microsecond => 1_000,
            Unit::Nanosecond => 1,
            _ => 0,
        }
    }

    /// `LargerOfTwoTemporalUnits`.
    pub fn larger(self, other: Unit) -> Unit {
        self.min(other)
    }

    /// `MaximumTemporalDurationRoundingIncrement`: none for the date units.
    pub fn maximum_increment(self) -> Option<i128> {
        match self {
            Unit::Year | Unit::Month | Unit::Week | Unit::Day => None,
            Unit::Hour => Some(24),
            Unit::Minute | Unit::Second => Some(60),
            _ => Some(1000),
        }
    }
}

/// The ten fields of a duration; years to milliseconds fit 64 bits for any valid duration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Duration {
    pub years: i64,
    pub months: i64,
    pub weeks: i64,
    pub days: i64,
    pub hours: i64,
    pub minutes: i64,
    pub seconds: i64,
    pub milliseconds: i64,
    pub microseconds: i128,
    pub nanoseconds: i128,
}

impl Duration {
    pub fn fields(&self) -> [i128; 10] {
        [
            self.years.into(),
            self.months.into(),
            self.weeks.into(),
            self.days.into(),
            self.hours.into(),
            self.minutes.into(),
            self.seconds.into(),
            self.milliseconds.into(),
            self.microseconds,
            self.nanoseconds,
        ]
    }

    /// `IsValidDuration` and the narrowing in one: the duration, or a RangeError.
    pub fn new(fields: [i128; 10]) -> R<Duration> {
        if fields.iter().any(|value| value.unsigned_abs() > 1 << 100) {
            return range("duration out of range");
        }
        let negative = fields.iter().any(|value| *value < 0);
        let positive = fields.iter().any(|value| *value > 0);
        if negative && positive {
            return range("duration fields must all have the same sign");
        }
        let limit = 1i128 << 32;
        if fields[..3].iter().any(|value| value.abs() >= limit) {
            return range("duration years, months or weeks out of range");
        }
        let bound = (MAX_TIME_DURATION + 1) / NS_PER_SECOND;
        if fields[3].abs() >= bound / 86_400 + 1 || fields[4].abs() > bound / 3_600 + 1 || fields[5].abs() > bound / 60 + 1 || fields[6].abs() > bound + 1 || fields[7].abs() > bound * 1_000 + 1 || fields[8].abs() > bound * 1_000_000 + 1 || fields[9].abs() > MAX_TIME_DURATION + 1 {
            return range("duration out of range");
        }
        let total = fields[3] * NS_PER_DAY + fields[4] * 3_600 * NS_PER_SECOND + fields[5] * 60 * NS_PER_SECOND + fields[6] * NS_PER_SECOND + fields[7] * 1_000_000 + fields[8] * 1_000 + fields[9];
        if total.abs() > MAX_TIME_DURATION {
            return range("duration out of range");
        }
        Ok(Duration {
            years: fields[0] as i64,
            months: fields[1] as i64,
            weeks: fields[2] as i64,
            days: fields[3] as i64,
            hours: fields[4] as i64,
            minutes: fields[5] as i64,
            seconds: fields[6] as i64,
            milliseconds: fields[7] as i64,
            microseconds: fields[8],
            nanoseconds: fields[9],
        })
    }

    pub fn sign(&self) -> i32 {
        for value in self.fields() {
            if value != 0 {
                return if value < 0 { -1 } else { 1 };
            }
        }
        0
    }

    pub fn negated(&self) -> Duration {
        let mut fields = self.fields();
        fields.iter_mut().for_each(|value| *value = -*value);
        Duration::new(fields).expect("a negated duration is valid")
    }

    /// `DefaultTemporalLargestUnit`.
    pub fn default_largest_unit(&self) -> Unit {
        let fields = self.fields();
        UNITS.iter().copied().zip(fields).find(|(_, value)| *value != 0).map_or(Unit::Nanosecond, |(unit, _)| unit)
    }

    pub fn has_calendar_units(&self) -> bool {
        self.years != 0 || self.months != 0 || self.weeks != 0
    }

    /// The time fields as nanoseconds.
    pub fn time_ns(&self) -> i128 {
        i128::from(self.hours) * 3_600 * NS_PER_SECOND + i128::from(self.minutes) * 60 * NS_PER_SECOND + i128::from(self.seconds) * NS_PER_SECOND + i128::from(self.milliseconds) * 1_000_000 + self.microseconds * 1_000 + self.nanoseconds
    }

    /// `ToInternalDurationRecordWith24HourDays`: days as 24 hours.
    pub fn time_ns_with_days(&self) -> i128 {
        self.time_ns() + i128::from(self.days) * NS_PER_DAY
    }

    pub fn date_part(&self) -> [i64; 4] {
        [self.years, self.months, self.weeks, self.days]
    }

    /// `TemporalDurationFromInternal`: the date part as it is, the time balanced into units up to `largest`.
    pub fn from_internal(date: [i64; 4], time: i128, largest: Unit) -> R<Duration> {
        let sign = if time < 0 { -1 } else { 1 };
        let mut left = time.abs();
        let mut days = 0;
        let mut hours = 0;
        let mut minutes = 0;
        let mut seconds = 0;
        let mut milliseconds = 0;
        let mut microseconds = 0;
        if largest.is_date() {
            days = left / NS_PER_DAY;
            left %= NS_PER_DAY;
        }
        if largest <= Unit::Hour {
            hours = left / Unit::Hour.ns();
            left %= Unit::Hour.ns();
        }
        if largest <= Unit::Minute {
            minutes = left / Unit::Minute.ns();
            left %= Unit::Minute.ns();
        }
        if largest <= Unit::Second {
            seconds = left / NS_PER_SECOND;
            left %= NS_PER_SECOND;
        }
        if largest <= Unit::Millisecond {
            milliseconds = left / 1_000_000;
            left %= 1_000_000;
        }
        if largest <= Unit::Microsecond {
            microseconds = left / 1_000;
            left %= 1_000;
        }
        let representable = |value: i128| value as f64 as i128;
        Duration::new([
            date[0].into(),
            date[1].into(),
            date[2].into(),
            representable(i128::from(date[3]) + sign * days),
            representable(sign * hours),
            representable(sign * minutes),
            representable(sign * seconds),
            representable(sign * milliseconds),
            representable(sign * microseconds),
            representable(sign * left),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_fields_share_a_sign() {
        assert!(Duration::new([1, 0, 0, 0, -1, 0, 0, 0, 0, 0]).is_err());
        assert!(Duration::new([-1, -2, 0, 0, -1, 0, 0, 0, 0, 0]).is_ok());
    }

    #[test]
    fn duration_limits() {
        assert!(Duration::new([1 << 32, 0, 0, 0, 0, 0, 0, 0, 0, 0]).is_err());
        assert!(Duration::new([0, 0, 0, 0, 0, 0, 9_007_199_254_740_992, 0, 0, 0]).is_err());
        assert!(Duration::new([0, 0, 0, 0, 0, 0, 9_007_199_254_740_991, 999, 999, 999]).is_ok());
        assert!(Duration::new([0, 0, 0, 0, 0, 0, 0, 0, 0, i128::MAX]).is_err());
    }

    #[test]
    fn internal_form_keeps_float_representable_values() {
        let duration = Duration::from_internal([0; 4], 18_014_398_509_481_981_000, Unit::Microsecond).ok().unwrap();
        assert_eq!(duration.microseconds % 4, 0);
    }

    #[test]
    fn time_balancing() {
        let (days, time) = Time::balance(-1);
        assert_eq!(days, -1);
        assert_eq!((time.hour, time.minute, time.second, time.nanosecond), (23, 59, 59, 999));
        assert_eq!(Time::from_ns(time.as_ns()), time);
    }
}
