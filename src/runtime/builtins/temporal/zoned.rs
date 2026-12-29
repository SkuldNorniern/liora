//! Instants and wall clock times of a time zone: the operations of the specification that turn one
//! into the other, add durations to an instant of a zone and take their difference.
use super::arith::{Duration, MIDNIGHT, Time, Unit};
use super::calendar::Calendar;
use super::cx::{R, range};
use super::iso::{self, Date, DateUnit, NS_MAX_INSTANT, NS_MIN_INSTANT, NS_PER_DAY, Overflow, datetime_within_limits};
use super::round::{self, Internal, Mode};
use super::zone::TimeZone;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Disambiguation {
    Compatible,
    Earlier,
    Later,
    Reject,
}

impl Disambiguation {
    pub fn parse(text: Option<&str>) -> Disambiguation {
        match text {
            Some("earlier") => Disambiguation::Earlier,
            Some("later") => Disambiguation::Later,
            Some("reject") => Disambiguation::Reject,
            _ => Disambiguation::Compatible,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OffsetOption {
    Use,
    Prefer,
    Ignore,
    Reject,
}

impl OffsetOption {
    pub fn parse(text: Option<&str>, default: OffsetOption) -> OffsetOption {
        match text {
            Some("use") => OffsetOption::Use,
            Some("prefer") => OffsetOption::Prefer,
            Some("ignore") => OffsetOption::Ignore,
            Some("reject") => OffsetOption::Reject,
            _ => default,
        }
    }
}

/// What a wall clock time is told about its offset: given by the caller, taken as UTC, or not given.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Behaviour {
    Option(i64),
    Exact,
    Wall,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Matching {
    Exactly,
    Minutes,
}

pub fn is_valid_epoch(ns: i128) -> bool {
    (NS_MIN_INSTANT..=NS_MAX_INSTANT).contains(&ns)
}

pub fn utc_epoch_ns(date: Date, time: Time) -> i128 {
    i128::from(date.epoch_days()) * NS_PER_DAY + time.as_ns()
}

fn checked(ns: i128) -> R<i128> {
    if is_valid_epoch(ns) {
        return Ok(ns);
    }
    range("epoch nanoseconds are outside the supported range")
}

/// `GetISODateTimeFor`.
pub fn date_time_for(zone: &TimeZone, epoch_ns: i128) -> (Date, Time) {
    let local = epoch_ns + i128::from(zone.offset_ns_at(epoch_ns));
    (iso::from_epoch_days(local.div_euclid(NS_PER_DAY) as i64), Time::from_ns(local.rem_euclid(NS_PER_DAY)))
}

/// `GetPossibleEpochNanoseconds`.
pub fn possible(zone: &TimeZone, date: Date, time: Time) -> R<Vec<i128>> {
    if !datetime_within_limits(date, time) {
        return range("date-time is outside the supported range");
    }
    let found = zone.possible_instants(utc_epoch_ns(date, time));
    for ns in &found {
        checked(*ns)?;
    }
    Ok(found)
}

fn shifted(date: Date, time: Time, ns: i128) -> (Date, Time) {
    let (days, time) = Time::balance(time.as_ns() + ns);
    (iso::from_epoch_days(date.epoch_days() + days as i64), time)
}

/// `DisambiguatePossibleEpochNanoseconds`.
pub fn disambiguate(found: &[i128], zone: &TimeZone, date: Date, time: Time, how: Disambiguation) -> R<i128> {
    match found {
        [only] => return Ok(*only),
        [first, .., last] => {
            return match how {
                Disambiguation::Earlier | Disambiguation::Compatible => Ok(*first),
                Disambiguation::Later => Ok(*last),
                Disambiguation::Reject => range("the wall clock time is ambiguous in this time zone"),
            };
        }
        [] => {}
    }
    if how == Disambiguation::Reject {
        return range("the wall clock time does not exist in this time zone");
    }
    let utc = utc_epoch_ns(date, time);
    let (before, after) = (checked(utc - NS_PER_DAY)?, checked(utc + NS_PER_DAY)?);
    let gap = i128::from(zone.offset_ns_at(after) - zone.offset_ns_at(before));
    let (target_date, target_time) = shifted(date, time, if how == Disambiguation::Earlier { -gap } else { gap });
    let candidates = possible(zone, target_date, target_time)?;
    let picked = if how == Disambiguation::Earlier { candidates.first() } else { candidates.last() };
    match picked {
        Some(ns) => Ok(*ns),
        None => range("the wall clock time does not exist in this time zone"),
    }
}

/// `GetEpochNanosecondsFor`.
pub fn epoch_ns_for(zone: &TimeZone, date: Date, time: Time, how: Disambiguation) -> R<i128> {
    let found = possible(zone, date, time)?;
    disambiguate(&found, zone, date, time, how)
}

/// `InterpretISODateTimeOffset`.
#[allow(clippy::too_many_arguments)]
pub fn interpret(date: Date, time: Time, behaviour: Behaviour, zone: &TimeZone, how: Disambiguation, offset: OffsetOption, matching: Matching) -> R<i128> {
    let offset_ns = match behaviour {
        Behaviour::Wall => return epoch_ns_for(zone, date, time, how),
        Behaviour::Option(_) if offset == OffsetOption::Ignore => return epoch_ns_for(zone, date, time, how),
        Behaviour::Exact => 0,
        Behaviour::Option(ns) => ns,
    };
    if behaviour == Behaviour::Exact || offset == OffsetOption::Use {
        if !datetime_within_limits(date, time) {
            return range("date-time is outside the supported range");
        }
        return checked(utc_epoch_ns(date, time) - i128::from(offset_ns));
    }
    let utc = utc_epoch_ns(date, time);
    if utc < NS_MIN_INSTANT || utc >= NS_MAX_INSTANT + NS_PER_DAY {
        return range("date-time is outside the supported range");
    }
    let found = possible(zone, date, time)?;
    for candidate in &found {
        let candidate_offset = utc - candidate;
        if candidate_offset == i128::from(offset_ns) {
            return Ok(*candidate);
        }
        if matching == Matching::Minutes && round::round_to_increment(candidate_offset, 60_000_000_000, Mode::HalfExpand) == i128::from(offset_ns) {
            return Ok(*candidate);
        }
    }
    if offset == OffsetOption::Reject {
        return range("the offset does not match the time zone");
    }
    disambiguate(&found, zone, date, time, how)
}

/// `GetStartOfDay`.
pub fn start_of_day(zone: &TimeZone, date: Date) -> R<i128> {
    let found = possible(zone, date, MIDNIGHT)?;
    if let Some(first) = found.first() {
        return Ok(*first);
    }
    let day_before = checked(utc_epoch_ns(date, MIDNIGHT) - NS_PER_DAY)?;
    match zone.next_transition(day_before) {
        Some(ns) => checked(ns),
        None => range("the start of the day does not exist in this time zone"),
    }
}

/// `AddInstant`.
pub fn add_instant(epoch_ns: i128, time_ns: i128) -> R<i128> {
    checked(epoch_ns + time_ns)
}

/// `AddZonedDateTime`.
pub fn add_zoned(epoch_ns: i128, zone: &TimeZone, calendar: Calendar, duration: &Duration, overflow: Overflow) -> R<i128> {
    add_parts(epoch_ns, zone, calendar, duration.date_part(), duration.time_ns(), overflow)
}

fn add_parts(epoch_ns: i128, zone: &TimeZone, calendar: Calendar, date_part: [i64; 4], time_ns: i128, overflow: Overflow) -> R<i128> {
    if date_part == [0; 4] {
        return add_instant(epoch_ns, time_ns);
    }
    let (date, time) = date_time_for(zone, epoch_ns);
    let added = calendar.date_add(date, date_part, overflow)?;
    let intermediate = epoch_ns_for(zone, added, time, Disambiguation::Compatible)?;
    add_instant(intermediate, time_ns)
}

/// The end of a duration whose time part is first balanced into whole days, as `round` and `total` read it.
pub fn add_zoned_balanced(epoch_ns: i128, zone: &TimeZone, calendar: Calendar, duration: &Duration) -> R<i128> {
    let (carried, rest) = Time::balance(duration.time_ns());
    let days = i128::from(duration.days) + carried;
    let Ok(days) = i64::try_from(days) else { return range("duration is out of range") };
    let [years, months, weeks, _] = duration.date_part();
    add_parts(epoch_ns, zone, calendar, [years, months, weeks, days], rest.as_ns(), Overflow::Constrain)
}

/// `DifferenceZonedDateTime`.
pub fn difference(ns1: i128, ns2: i128, zone: &TimeZone, calendar: Calendar, largest: Unit) -> R<Internal> {
    if ns1 == ns2 {
        return Ok(Internal { date: [0; 4], time: 0 });
    }
    let (start_date, start_time) = date_time_for(zone, ns1);
    let (end_date, end_time) = date_time_for(zone, ns2);
    if start_date == end_date {
        return Ok(Internal { date: [0; 4], time: ns2 - ns1 });
    }
    let sign: i128 = if ns2 < ns1 { -1 } else { 1 };
    let most = if sign == 1 { 2 } else { 1 };
    let mut correction: i128 = 0;
    let mut time_difference = end_time.as_ns() - start_time.as_ns();
    if time_difference.signum() == -sign {
        correction += 1;
    }
    while correction <= most {
        let intermediate_date = iso::from_epoch_days(end_date.epoch_days() - (correction * sign) as i64);
        let intermediate = epoch_ns_for(zone, intermediate_date, start_time, Disambiguation::Compatible)?;
        time_difference = ns2 - intermediate;
        if time_difference.signum() != -sign {
            let date_largest = largest.larger(Unit::Day);
            let (years, months, weeks, days) = calendar.date_until(start_date, intermediate_date, date_unit(date_largest));
            return Ok(Internal { date: [years, months, weeks, days], time: time_difference });
        }
        correction += 1;
    }
    range("difference could not be resolved")
}

pub fn date_unit(unit: Unit) -> DateUnit {
    match unit {
        Unit::Year => DateUnit::Year,
        Unit::Month => DateUnit::Month,
        Unit::Week => DateUnit::Week,
        _ => DateUnit::Day,
    }
}

/// `DifferenceZonedDateTimeWithRounding`.
#[allow(clippy::too_many_arguments)]
pub fn difference_with_rounding(ns1: i128, ns2: i128, zone: &TimeZone, calendar: Calendar, largest: Unit, increment: i128, smallest: Unit, mode: Mode) -> R<Internal> {
    if largest.is_time() {
        let rounded = round::round_to_increment(ns2 - ns1, smallest.ns() * increment, mode);
        return Ok(Internal { date: [0; 4], time: rounded });
    }
    let internal = difference(ns1, ns2, zone, calendar, largest)?;
    if smallest == Unit::Nanosecond && increment == 1 {
        return Ok(internal);
    }
    let (date, time) = date_time_for(zone, ns1);
    let origin = round::Origin { date, time, calendar, zone: Some(*zone) };
    Ok(round::round_relative_duration(internal, ns2, &origin, largest, increment, smallest, mode)?.0)
}

/// `DifferenceZonedDateTimeWithTotal`.
pub fn total(ns1: i128, ns2: i128, zone: &TimeZone, calendar: Calendar, unit: Unit) -> R<f64> {
    if unit.is_time() {
        return Ok(round::total_of(ns2 - ns1, unit));
    }
    let internal = difference(ns1, ns2, zone, calendar, unit)?;
    let (date, time) = date_time_for(zone, ns1);
    let origin = round::Origin { date, time, calendar, zone: Some(*zone) };
    round::total_relative_duration(internal, ns2, &origin, unit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::builtins::temporal::zone::parse_identifier;

    fn new_york() -> Option<TimeZone> {
        parse_identifier("America/New_York").ok()
    }

    const SECOND: i128 = 1_000_000_000;

    fn time(hour: u8, minute: u8) -> Time {
        Time { hour, minute, ..MIDNIGHT }
    }

    #[test]
    fn a_skipped_wall_time_moves_by_the_gap() {
        let Some(zone) = new_york() else { return };
        let date = Date { year: 2024, month: 3, day: 10 };
        let at = |how| epoch_ns_for(&zone, date, time(2, 30), how).ok().map(|ns| ns / SECOND);
        assert_eq!(at(Disambiguation::Compatible), Some(1_710_055_800));
        assert_eq!(at(Disambiguation::Later), Some(1_710_055_800));
        assert_eq!(at(Disambiguation::Earlier), Some(1_710_052_200));
        assert_eq!(at(Disambiguation::Reject), None);
    }

    #[test]
    fn a_repeated_wall_time_has_two_instants() {
        let Some(zone) = new_york() else { return };
        let date = Date { year: 2024, month: 11, day: 3 };
        let at = |how| epoch_ns_for(&zone, date, time(1, 30), how).ok().map(|ns| ns / SECOND);
        assert_eq!(at(Disambiguation::Compatible), Some(1_730_611_800));
        assert_eq!(at(Disambiguation::Earlier), Some(1_730_611_800));
        assert_eq!(at(Disambiguation::Later), Some(1_730_615_400));
        assert_eq!(at(Disambiguation::Reject), None);
    }

    #[test]
    fn offsets_pick_the_matching_instant_of_an_overlap() {
        let Some(zone) = new_york() else { return };
        let date = Date { year: 2024, month: 11, day: 3 };
        let hour = 3_600_000_000_000;
        let at = |offset, how| interpret(date, time(1, 30), Behaviour::Option(offset), &zone, Disambiguation::Compatible, how, Matching::Exactly).ok().map(|ns| ns / SECOND);
        assert_eq!(at(-4 * hour, OffsetOption::Reject), Some(1_730_611_800));
        assert_eq!(at(-5 * hour, OffsetOption::Reject), Some(1_730_615_400));
        assert_eq!(at(-6 * hour, OffsetOption::Reject), None);
        assert_eq!(at(-6 * hour, OffsetOption::Prefer), Some(1_730_611_800));
        assert_eq!(at(-6 * hour, OffsetOption::Use), Some(1_730_611_800 + 2 * 3600));
    }

    #[test]
    fn days_are_as_long_as_the_zone_says() {
        let Some(zone) = new_york() else { return };
        let day = |day| start_of_day(&zone, Date { year: 2024, month: 3, day }).ok();
        let (start, next) = (day(10).expect("start"), day(11).expect("next"));
        assert_eq!((next - start) / SECOND, 23 * 3600);
        assert_eq!(start / SECOND, 1_710_046_800);
    }

    #[test]
    fn a_day_with_no_midnight_starts_at_the_transition() {
        let Ok(zone) = parse_identifier("America/Sao_Paulo") else { return };
        let start = start_of_day(&zone, Date { year: 2018, month: 11, day: 4 }).expect("start of day");
        assert_eq!(date_time_for(&zone, start), (Date { year: 2018, month: 11, day: 4 }, time(1, 0)));
    }

    // Windows itself knows no offsets from before standard time.
    #[cfg(not(windows))]
    #[test]
    fn historical_offsets_keep_their_seconds() {
        let Some(zone) = new_york() else { return };
        assert_eq!(zone.offset_ns_at(-3_000_000_000 * SECOND) / SECOND as i64, -17_762);
    }

    #[test]
    fn a_month_added_in_a_zone_keeps_the_wall_time() {
        let Some(zone) = new_york() else { return };
        let start = epoch_ns_for(&zone, Date { year: 2024, month: 3, day: 9 }, time(12, 0), Disambiguation::Compatible).expect("start");
        let month = Duration::new([0, 0, 0, 1, 0, 0, 0, 0, 0, 0]).expect("duration");
        let end = add_zoned(start, &zone, Calendar::Iso8601, &month, Overflow::Constrain).expect("sum");
        assert_eq!(date_time_for(&zone, end), (Date { year: 2024, month: 3, day: 10 }, time(12, 0)));
        assert_eq!((end - start) / SECOND, 23 * 3600);
    }

    #[test]
    fn the_difference_counts_days_of_the_zone() {
        let Some(zone) = new_york() else { return };
        let one = epoch_ns_for(&zone, Date { year: 2024, month: 3, day: 9 }, time(12, 0), Disambiguation::Compatible).expect("one");
        let two = epoch_ns_for(&zone, Date { year: 2024, month: 3, day: 10 }, time(12, 0), Disambiguation::Compatible).expect("two");
        let found = difference(one, two, &zone, Calendar::Iso8601, Unit::Day).expect("difference");
        assert_eq!((found.date, found.time), ([0, 0, 0, 1], 0));
    }

    #[test]
    fn links_name_the_same_zone() {
        let (Ok(link), Ok(primary)) = (parse_identifier("asia/calcutta"), parse_identifier("Asia/Kolkata")) else { return };
        assert_eq!(link.id(), "Asia/Calcutta");
        assert!(link == primary);
    }

    #[test]
    fn zones_of_two_countries_differ() {
        let (Ok(one), Ok(other)) = (parse_identifier("America/Curacao"), parse_identifier("America/Kralendijk")) else { return };
        assert!(one != other);
    }
}
