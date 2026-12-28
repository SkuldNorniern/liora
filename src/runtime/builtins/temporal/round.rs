//! Rounding integers to increments, and the nudging of a duration to a calendar unit.
use std::cmp::Ordering;

use super::arith::{Duration, Time, Unit};
use super::calendar::Calendar;
use super::cx::{R, range};
use super::iso::{self, Date, DateUnit, NS_PER_DAY, Overflow};
use super::zone::TimeZone;
use super::zoned::{self, Disambiguation};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Ceil,
    Floor,
    Expand,
    Trunc,
    HalfCeil,
    HalfFloor,
    HalfExpand,
    HalfTrunc,
    HalfEven,
}

impl Mode {
    pub fn parse(text: &str) -> Option<Mode> {
        Some(match text {
            "ceil" => Mode::Ceil,
            "floor" => Mode::Floor,
            "expand" => Mode::Expand,
            "trunc" => Mode::Trunc,
            "halfCeil" => Mode::HalfCeil,
            "halfFloor" => Mode::HalfFloor,
            "halfExpand" => Mode::HalfExpand,
            "halfTrunc" => Mode::HalfTrunc,
            "halfEven" => Mode::HalfEven,
            _ => return None,
        })
    }

    /// `NegateRoundingMode`.
    pub fn negated(self) -> Mode {
        match self {
            Mode::Ceil => Mode::Floor,
            Mode::Floor => Mode::Ceil,
            Mode::HalfCeil => Mode::HalfFloor,
            Mode::HalfFloor => Mode::HalfCeil,
            other => other,
        }
    }

    /// `GetUnsignedRoundingMode`.
    fn unsigned(self, negative: bool) -> Unsigned {
        match self {
            Mode::Ceil => if negative { Unsigned::Zero } else { Unsigned::Infinity },
            Mode::Floor => if negative { Unsigned::Infinity } else { Unsigned::Zero },
            Mode::Expand => Unsigned::Infinity,
            Mode::Trunc => Unsigned::Zero,
            Mode::HalfCeil => if negative { Unsigned::HalfZero } else { Unsigned::HalfInfinity },
            Mode::HalfFloor => if negative { Unsigned::HalfInfinity } else { Unsigned::HalfZero },
            Mode::HalfExpand => Unsigned::HalfInfinity,
            Mode::HalfTrunc => Unsigned::HalfZero,
            Mode::HalfEven => Unsigned::HalfEven,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Unsigned {
    Zero,
    Infinity,
    HalfZero,
    HalfInfinity,
    HalfEven,
}

/// Whether the value `lower + fraction` (fraction `numerator / denominator`, in increments) rounds up.
fn rounds_up(numerator: i128, denominator: i128, mode: Unsigned, lower_is_even: bool) -> bool {
    if numerator == 0 {
        return false;
    }
    if numerator == denominator {
        return true;
    }
    match mode {
        Unsigned::Zero => false,
        Unsigned::Infinity => true,
        _ => match (2 * numerator).cmp(&denominator) {
            Ordering::Less => false,
            Ordering::Greater => true,
            Ordering::Equal => match mode {
                Unsigned::HalfZero => false,
                Unsigned::HalfInfinity => true,
                _ => !lower_is_even,
            },
        },
    }
}

/// `RoundNumberToIncrement` for an integer: `x` rounded to a multiple of `increment`.
pub fn round_to_increment(x: i128, increment: i128, mode: Mode) -> i128 {
    let negative = x < 0;
    let magnitude = x.abs();
    let lower = magnitude / increment;
    let remainder = magnitude % increment;
    let up = rounds_up(remainder, increment, mode.unsigned(negative), lower % 2 == 0);
    let rounded = (lower + i128::from(up)) * increment;
    if negative { -rounded } else { rounded }
}

/// `RoundNumberToIncrementAsIfPositive` for an integer.
pub fn round_as_if_positive(x: i128, increment: i128, mode: Mode) -> i128 {
    let lower = x.div_euclid(increment);
    let remainder = x.rem_euclid(increment);
    let up = rounds_up(remainder, increment, mode.unsigned(false), lower % 2 == 0);
    (lower + i128::from(up)) * increment
}

/// `RoundTime`: the days carried and the rounded time.
pub fn round_time(time: Time, increment: i128, unit: Unit, mode: Mode) -> (i128, Time) {
    let length = unit.ns();
    let rounded = round_as_if_positive(time.as_ns(), length * increment, mode);
    Time::balance(rounded)
}

/// A duration split into its calendar part and a count of nanoseconds, as the rounding works on it.
#[derive(Clone, Copy, Debug)]
pub struct Internal {
    pub date: [i64; 4],
    pub time: i128,
}

impl Internal {
    pub fn sign(&self) -> i32 {
        for value in self.date {
            if value != 0 {
                return if value < 0 { -1 } else { 1 };
            }
        }
        self.time.signum() as i32
    }

    pub fn from_duration(duration: &Duration) -> Internal {
        Internal { date: duration.date_part(), time: duration.time_ns() }
    }
}

pub struct Origin {
    pub date: Date,
    pub time: Time,
    pub calendar: Calendar,
    pub zone: Option<TimeZone>,
}

impl Origin {
    fn epoch_ns(&self, date: Date, time: Time) -> R<i128> {
        match &self.zone {
            Some(zone) => zoned::epoch_ns_for(zone, date, time, Disambiguation::Compatible),
            None => Ok(i128::from(date.epoch_days()) * NS_PER_DAY + time.as_ns()),
        }
    }
}

struct Nudged {
    duration: Internal,
    epoch_ns: i128,
    expanded: bool,
    total: f64,
}

fn date_unit_of(unit: Unit) -> DateUnit {
    match unit {
        Unit::Year => DateUnit::Year,
        Unit::Month => DateUnit::Month,
        Unit::Week => DateUnit::Week,
        _ => DateUnit::Day,
    }
}

fn add_internal(origin: &Origin, duration: [i64; 4]) -> R<Date> {
    origin.calendar.date_add(origin.date, duration, Overflow::Constrain)
}

fn nudge_to_calendar_unit(sign: i64, duration: Internal, dest_ns: i128, origin: &Origin, increment: i128, unit: Unit, mode: Mode) -> R<Nudged> {
    let [years, months, weeks, days] = duration.date;
    let step = increment as i64 * sign;
    let truncate = |value: i64| round_to_increment(value.into(), increment, Mode::Trunc) as i64;
    let window = |r1: i64| -> ([i64; 4], [i64; 4]) {
        let r2 = r1 + step;
        match unit {
            Unit::Year => ([r1, 0, 0, 0], [r2, 0, 0, 0]),
            Unit::Month => ([years, r1, 0, 0], [years, r2, 0, 0]),
            Unit::Week => ([years, months, r1, 0], [years, months, r2, 0]),
            _ => ([years, months, weeks, r1], [years, months, weeks, r2]),
        }
    };
    let mut r1 = match unit {
        Unit::Year => truncate(years),
        Unit::Month => truncate(months),
        Unit::Week => {
            let weeks_start = add_internal(origin, [years, months, 0, 0])?;
            let weeks_end = iso::from_epoch_days(weeks_start.epoch_days() + days);
            let until = origin.calendar.date_until(weeks_start, weeks_end, DateUnit::Week);
            truncate(weeks + until.2)
        }
        _ => truncate(days),
    };
    let (mut start, mut end) = window(r1);
    let mut start_ns = origin.epoch_ns(add_internal(origin, start)?, origin.time)?;
    let mut end_ns = origin.epoch_ns(add_internal(origin, end)?, origin.time)?;
    if i128::from(sign) * (dest_ns - end_ns) > 0 {
        r1 += step;
        (start, end) = window(r1);
        start_ns = origin.epoch_ns(add_internal(origin, start)?, origin.time)?;
        end_ns = origin.epoch_ns(add_internal(origin, end)?, origin.time)?;
    }
    let (numerator, denominator) = (dest_ns - start_ns, end_ns - start_ns);
    if denominator == 0 || numerator.signum() * denominator.signum() < 0 || numerator.abs() > denominator.abs() {
        return range("duration is out of range of the calendar unit");
    }
    let (numerator, denominator) = (numerator.abs(), denominator.abs());
    let negative = sign < 0;
    let lower = i128::from(r1.abs());
    let up = rounds_up(numerator, denominator, mode.unsigned(negative), (lower / increment) % 2 == 0);
    let total = exact_ratio(i128::from(r1) * denominator + numerator * increment * i128::from(sign), denominator);
    let (chosen, epoch_ns) = if up { (end, end_ns) } else { (start, start_ns) };
    Ok(Nudged { duration: Internal { date: chosen, time: 0 }, epoch_ns, expanded: up, total })
}

fn nudge_to_day_or_time(duration: Internal, dest_ns: i128, largest: Unit, increment: i128, unit: Unit, mode: Mode) -> Nudged {
    let time = duration.time + i128::from(duration.date[3]) * NS_PER_DAY;
    let length = unit.ns();
    let rounded = round_to_increment(time, length * increment, mode);
    let difference = rounded - time;
    let whole_days = time / NS_PER_DAY;
    let rounded_days = rounded / NS_PER_DAY;
    let delta = rounded_days - whole_days;
    let expanded = delta.signum() == time.signum() && delta != 0;
    let (days, remainder) = if largest.larger(Unit::Day) == largest { (rounded_days, rounded - rounded_days * NS_PER_DAY) } else { (0, rounded) };
    let total = exact_ratio(time, length);
    Nudged {
        duration: Internal { date: [duration.date[0], duration.date[1], duration.date[2], days as i64], time: remainder },
        epoch_ns: dest_ns + difference,
        expanded,
        total,
    }
}

fn nudge_to_zoned_time(sign: i64, duration: Internal, origin: &Origin, increment: i128, unit: Unit, mode: Mode) -> R<Nudged> {
    let start = add_internal(origin, duration.date)?;
    let end = iso::from_epoch_days(start.epoch_days() + sign);
    let start_ns = origin.epoch_ns(start, origin.time)?;
    let end_ns = origin.epoch_ns(end, origin.time)?;
    let day_span = end_ns - start_ns;
    if day_span.signum() != i128::from(sign) {
        return range("the day has no length in this time zone");
    }
    let length = unit.ns() * increment;
    let rounded = round_to_increment(duration.time, length, mode);
    let beyond = rounded - day_span;
    let (time, nudged_ns, delta) = if beyond.signum() != -i128::from(sign) {
        let again = round_to_increment(beyond, length, mode);
        (again, end_ns + again, sign)
    } else {
        (rounded, start_ns + rounded, 0)
    };
    let [years, months, weeks, days] = duration.date;
    Ok(Nudged { duration: Internal { date: [years, months, weeks, days + delta], time }, epoch_ns: nudged_ns, expanded: delta != 0, total: 0.0 })
}

fn bubble(mut duration: Internal, nudged_ns: i128, origin: &Origin, largest: Unit, smallest: Unit) -> R<Internal> {
    if smallest == Unit::Year {
        return Ok(duration);
    }
    let sign = i64::from(duration.sign());
    let mut index = smallest as usize;
    while index > largest as usize {
        index -= 1;
        let unit = super::arith::UNITS[index];
        if unit != Unit::Week || largest == Unit::Week {
            let [years, months, weeks, days] = duration.date;
            let end_duration = match unit {
                Unit::Year => [years + sign, 0, 0, 0],
                Unit::Month => [years, months + sign, 0, 0],
                Unit::Week => [years, months, weeks + sign, 0],
                _ => [years, months, weeks, days + sign],
            };
            let end = add_internal(origin, end_duration)?;
            let end_ns = origin.epoch_ns(end, origin.time)?;
            if i128::from(sign) * (nudged_ns - end_ns) >= 0 {
                duration = Internal { date: end_duration, time: 0 };
            } else {
                break;
            }
        }
    }
    Ok(duration)
}

/// `RoundRelativeDuration` with no time zone: `dest_ns` is where the duration ends, counted from `origin`.
pub fn round_relative_duration(duration: Internal, dest_ns: i128, origin: &Origin, largest: Unit, increment: i128, smallest: Unit, mode: Mode) -> R<(Internal, f64)> {
    let sign = if duration.sign() < 0 { -1 } else { 1 };
    let nudged = if smallest.is_calendar() || (origin.zone.is_some() && smallest == Unit::Day) {
        nudge_to_calendar_unit(sign, duration, dest_ns, origin, increment, smallest, mode)?
    } else if origin.zone.is_some() {
        nudge_to_zoned_time(sign, duration, origin, increment, smallest, mode)?
    } else {
        nudge_to_day_or_time(duration, dest_ns, largest, increment, smallest, mode)
    };
    let mut result = nudged.duration;
    if nudged.expanded && smallest != Unit::Week {
        result = bubble(result, nudged.epoch_ns, origin, largest, smallest.larger(Unit::Day))?;
    }
    Ok((result, nudged.total))
}

/// `TotalRelativeDuration`'s counterpart for the time units: the exact count of `unit` in `ns`.
pub fn total_of(ns: i128, unit: Unit) -> f64 {
    let length = unit.ns();
    if ns % length == 0 {
        return (ns / length) as f64;
    }
    exact_ratio(ns, length)
}

/// `numerator / denominator` rounded once to the nearest double; the denominator is below 2^50.
pub fn exact_ratio(numerator: i128, denominator: i128) -> f64 {
    if numerator == 0 {
        return 0.0;
    }
    let negative = (numerator < 0) != (denominator < 0);
    let (n, d) = (numerator.unsigned_abs(), denominator.unsigned_abs());
    let bits = |x: u128| 128 - x.leading_zeros() as i32;
    let shift = (67 - (bits(n) - bits(d))).max(0);
    let scaled = n << shift;
    let quotient = (scaled / d) | u128::from(scaled % d != 0);
    let value = quotient as f64 * 2f64.powi(-shift);
    if negative { -value } else { value }
}

fn date_unit(unit: Unit) -> DateUnit {
    date_unit_of(unit)
}

/// `DifferenceISODateTime`.
pub fn difference_iso_date_time(d1: Date, t1: Time, d2: Date, t2: Time, calendar: Calendar, largest: Unit) -> R<Internal> {
    let mut time = t2.as_ns() - t1.as_ns();
    let time_sign = time.signum() as i32;
    let date_sign = iso::compare(d1, d2);
    let mut adjusted = d2;
    if time_sign != 0 && time_sign == date_sign {
        adjusted = iso::from_epoch_days(d2.epoch_days() + i64::from(time_sign));
        time -= i128::from(time_sign) * NS_PER_DAY;
    }
    let date_largest = largest.larger(Unit::Day);
    let (years, months, weeks, mut days) = calendar.date_until(d1, adjusted, date_unit(date_largest));
    if largest != date_largest {
        time += i128::from(days) * NS_PER_DAY;
        days = 0;
    }
    Ok(Internal { date: [years, months, weeks, days], time })
}

/// `DifferencePlainDateTimeWithRounding`.
#[allow(clippy::too_many_arguments)]
pub fn difference_with_rounding(d1: Date, t1: Time, d2: Date, t2: Time, calendar: Calendar, largest: Unit, increment: i128, smallest: Unit, mode: Mode) -> R<Internal> {
    if d1 == d2 && t1 == t2 {
        return Ok(Internal { date: [0; 4], time: 0 });
    }
    let difference = difference_iso_date_time(d1, t1, d2, t2, calendar, largest)?;
    if smallest == Unit::Nanosecond && increment == 1 {
        return Ok(difference);
    }
    let dest = i128::from(d2.epoch_days()) * NS_PER_DAY + t2.as_ns();
    let origin = Origin { date: d1, time: t1, calendar, zone: None };
    Ok(round_relative_duration(difference, dest, &origin, largest, increment, smallest, mode)?.0)
}

/// `TotalRelativeDuration`: the count of `unit` in `duration`, ending at `dest_ns` from the origin.
pub fn total_relative_duration(duration: Internal, dest_ns: i128, origin: &Origin, unit: Unit) -> R<f64> {
    if unit.is_calendar() || (origin.zone.is_some() && unit == Unit::Day) {
        if duration.sign() == 0 && origin.zone.is_none() {
            return Ok(0.0);
        }
        let sign = if duration.sign() < 0 { -1 } else { 1 };
        return Ok(nudge_to_calendar_unit(sign, duration, dest_ns, origin, 1, unit, Mode::Trunc)?.total);
    }
    Ok(total_of(duration.time + i128::from(duration.date[3]) * NS_PER_DAY, unit))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn increments_round_by_mode() {
        assert_eq!(round_to_increment(25, 10, Mode::HalfExpand), 30);
        assert_eq!(round_to_increment(25, 10, Mode::HalfEven), 20);
        assert_eq!(round_to_increment(-25, 10, Mode::HalfExpand), -30);
        assert_eq!(round_to_increment(-25, 10, Mode::HalfCeil), -20);
        assert_eq!(round_to_increment(-21, 10, Mode::Floor), -30);
        assert_eq!(round_to_increment(-29, 10, Mode::Trunc), -20);
    }

    #[test]
    fn ratios_are_rounded_once() {
        assert_eq!(exact_ratio(1, 3), 1.0 / 3.0);
        assert_eq!(exact_ratio(-7, 2), -3.5);
        assert_eq!(exact_ratio(0, 9), 0.0);
        assert_eq!(exact_ratio(5, 5), 1.0);
        assert_eq!(total_of(90 * 60 * 1_000_000_000, Unit::Hour), 1.5);
    }

    #[test]
    fn a_window_that_ends_before_the_destination_moves_on() {
        let origin = Origin { date: Date { year: 2020, month: 2, day: 29 }, time: crate::runtime::builtins::temporal::arith::MIDNIGHT, calendar: Calendar::Iso8601, zone: None };
        let dest = i128::from(Date { year: 2021, month: 2, day: 28 }.epoch_days()) * NS_PER_DAY + 3_600_000_000_000;
        let internal = Internal { date: [1, 0, 0, 0], time: 3_600_000_000_000 };
        let total = total_relative_duration(internal, dest, &origin, Unit::Year).ok().unwrap();
        assert_eq!(total, 1.0001141552511414);
    }
}
