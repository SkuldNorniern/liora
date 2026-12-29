//! `Temporal.Duration`.
use super::arith::{Duration, MAX_TIME_DURATION, MIDNIGHT, Time, Unit};
use super::coerce::{self, is_object};
use super::cx::{Cx, R, Throw, range, type_error};
use super::format::duration_text;
use super::iso::{Date, NS_PER_DAY, Overflow};
use super::locale;
use super::options::{Group, Opts, to_integer_if_integral, validate_increment, validate_unit};
use super::parse::{Goal, parse_duration, parse_iso_date_time};
use super::plain_date::arg;
use super::round::{self, Internal, Mode, Origin};
use super::zone::TimeZone;
use super::zoned::{self, Behaviour, Disambiguation, Matching, OffsetOption};
use super::{DURATION, Def, Record, create, def, initialize, this_record};
use crate::runtime::builtins::number_to_value;
use crate::runtime::{Heap, JsStr, Value};

pub static DEFS: &[Def] = &[
    def!(ctor DURATION, 0, new construct),
    def!(static DURATION, "from", 1, task from),
    def!(static DURATION, "compare", 2, task compare),
    def!(get DURATION, "years", sync years),
    def!(get DURATION, "months", sync months),
    def!(get DURATION, "weeks", sync weeks),
    def!(get DURATION, "days", sync days),
    def!(get DURATION, "hours", sync hours),
    def!(get DURATION, "minutes", sync minutes),
    def!(get DURATION, "seconds", sync seconds),
    def!(get DURATION, "milliseconds", sync milliseconds),
    def!(get DURATION, "microseconds", sync microseconds),
    def!(get DURATION, "nanoseconds", sync nanoseconds),
    def!(get DURATION, "sign", sync sign),
    def!(get DURATION, "blank", sync blank),
    def!(method DURATION, "with", 1, task with),
    def!(method DURATION, "negated", 0, sync negated),
    def!(method DURATION, "abs", 0, sync abs),
    def!(method DURATION, "add", 1, task add),
    def!(method DURATION, "subtract", 1, task subtract),
    def!(method DURATION, "round", 1, task round_duration),
    def!(method DURATION, "total", 1, task total),
    def!(method DURATION, "toString", 0, task to_string),
    def!(method DURATION, "toLocaleString", 0, task to_locale_string),
    def!(method DURATION, "toJSON", 0, sync to_json),
    def!(method DURATION, "valueOf", 0, sync value_of),
];

fn this_duration(heap: &Heap, args: &[Value]) -> R<Duration> {
    match this_record(heap, args, DURATION)? {
        Record::Duration(duration) => Ok(duration),
        _ => unreachable!(),
    }
}

pub fn create_duration(heap: &mut Heap, duration: Duration) -> Value {
    create(heap, DURATION, Record::Duration(duration))
}

fn to_i128(value: f64) -> i128 {
    value as i128
}

async fn construct(cx: Cx, args: Vec<Value>) -> R<Value> {
    let mut fields = [0i128; 10];
    for (index, slot) in fields.iter_mut().enumerate() {
        let value = arg(&args, index + 1);
        if !matches!(value, Value::Undefined) {
            *slot = to_i128(to_integer_if_integral(&cx, value).await?);
        }
    }
    let duration = Duration::new(fields)?;
    Ok(initialize(cx.heap(), &args[0], Record::Duration(duration)))
}

const FIELD_NAMES: [&str; 10] = ["years", "months", "weeks", "days", "hours", "minutes", "seconds", "milliseconds", "microseconds", "nanoseconds"];

/// `ToTemporalPartialDurationRecord`.
async fn partial_record(cx: &Cx, item: &Value) -> R<[Option<i128>; 10]> {
    if !is_object(item) {
        return type_error("duration like must be an object");
    }
    let mut out = [None; 10];
    let mut any = false;
    for name in ["days", "hours", "microseconds", "milliseconds", "minutes", "months", "nanoseconds", "seconds", "weeks", "years"] {
        let value = cx.get(item, name).await;
        if !matches!(value, Value::Undefined) {
            any = true;
            let slot = FIELD_NAMES.iter().position(|candidate| *candidate == name).unwrap_or(0);
            out[slot] = Some(to_i128(to_integer_if_integral(cx, value).await?));
        }
    }
    if !any {
        return type_error("duration like needs at least one field");
    }
    Ok(out)
}

/// `ToTemporalDuration`.
pub async fn to_temporal_duration(cx: &Cx, item: Value) -> R<Duration> {
    if is_object(&item) {
        if let Some(Record::Duration(duration)) = super::record(cx.heap(), &item) {
            return Ok(duration);
        }
        let partial = partial_record(cx, &item).await?;
        return Duration::new(partial.map(|value| value.unwrap_or(0)));
    }
    match &item {
        Value::String(text) => parse_duration(text.as_str()),
        _ => type_error("duration must be an object or a string"),
    }
}

async fn from(cx: Cx, args: Vec<Value>) -> R<Value> {
    let duration = to_temporal_duration(&cx, arg(&args, 1)).await?;
    Ok(create_duration(cx.heap(), duration))
}

/// What `relativeTo` names: a plain date, or an instant of a time zone.
#[derive(Clone, Copy)]
pub enum Relative {
    Plain(Date, super::calendar::Calendar),
    Zoned(i128, TimeZone, super::calendar::Calendar),
}

fn offset_behaviour(parsed: &super::parse::Parsed) -> (Behaviour, Matching) {
    if parsed.utc {
        return (Behaviour::Exact, Matching::Exactly);
    }
    match parsed.offset_ns {
        Some(ns) if ns % 60_000_000_000 == 0 => (Behaviour::Option(ns), Matching::Minutes),
        Some(ns) => (Behaviour::Option(ns), Matching::Exactly),
        None => (Behaviour::Wall, Matching::Exactly),
    }
}

/// `ToRelativeTemporalObject`.
pub async fn relative_to(cx: &Cx, options: &Opts) -> R<Option<Relative>> {
    let value = options.get(cx, "relativeTo").await;
    if matches!(value, Value::Undefined) {
        return Ok(None);
    }
    if is_object(&value) {
        match super::record(cx.heap(), &value) {
            Some(Record::Date(date, calendar)) | Some(Record::DateTime(date, _, calendar)) => return Ok(Some(Relative::Plain(date, calendar))),
            Some(Record::Zoned(ns, zone, calendar)) => return Ok(Some(Relative::Zoned(ns, zone, calendar))),
            _ => {}
        }
        let calendar = coerce::calendar_with_iso_default(cx, &value).await?;
        let names = calendar.names_with(super::calendar::Kind::Date, &["hour", "microsecond", "millisecond", "minute", "nanosecond", "offset", "second", "timeZone"]);
        let fields = coerce::prepare_calendar_fields(cx, &value, &names, &[], false).await?;
        let date = calendar.date_from_fields(&fields, Overflow::Constrain)?;
        let time = coerce::time_from_fields(&fields, Overflow::Constrain)?;
        if let Some(zone_text) = &fields.time_zone {
            let zone = super::zone::parse_identifier(zone_text)?;
            let (behaviour, matching) = match fields.offset.as_deref().and_then(super::parse::parse_offset_ns) {
                Some(ns) => (Behaviour::Option(ns), if ns % 60_000_000_000 == 0 { Matching::Minutes } else { Matching::Exactly }),
                None => (Behaviour::Wall, Matching::Exactly),
            };
            let ns = zoned::interpret(date, time, behaviour, &zone, Disambiguation::Compatible, OffsetOption::Reject, matching)?;
            return Ok(Some(Relative::Zoned(ns, zone, calendar)));
        }
        if !date.within_limits() {
            return range("date is outside the supported range");
        }
        return Ok(Some(Relative::Plain(date, calendar)));
    }
    let Value::String(text) = &value else { return type_error("relativeTo must be an object or a string") };
    let parsed = match parse_iso_date_time(text.as_str(), Goal::DateTime) {
        Ok(parsed) => parsed,
        Err(_) => parse_iso_date_time(text.as_str(), Goal::ZonedDateTime)?,
    };
    let calendar = match &parsed.calendar {
        Some(id) => super::calendar::Calendar::parse(id)?,
        None => super::calendar::Calendar::Iso8601,
    };
    if let Some(zone_name) = &parsed.time_zone {
        let zone = super::zone::parse_identifier(zone_name)?;
        let (behaviour, matching) = offset_behaviour(&parsed);
        let ns = zoned::interpret(parsed.date(), parsed.time.unwrap_or(MIDNIGHT), behaviour, &zone, Disambiguation::Compatible, OffsetOption::Reject, matching)?;
        return Ok(Some(Relative::Zoned(ns, zone, calendar)));
    }
    let date = parsed.date();
    if !date.within_limits() {
        return range("date is outside the supported range");
    }
    Ok(Some(Relative::Plain(date, calendar)))
}

fn end_of(origin: Date, calendar: super::calendar::Calendar, duration: &Duration) -> R<i128> {
    if !super::iso::datetime_within_limits(origin, MIDNIGHT) {
        return range("relativeTo is outside the supported range");
    }
    let (carried, rest) = Time::balance(duration.time_ns());
    let days = i128::from(duration.days) + carried;
    let date = calendar.date_add(origin, [duration.years, duration.months, duration.weeks, i64::try_from(days).map_err(|_| Throw::Range("duration out of range".into()))?], Overflow::Constrain)?;
    Ok(i128::from(date.epoch_days()) * NS_PER_DAY + rest.as_ns())
}

async fn compare(cx: Cx, args: Vec<Value>) -> R<Value> {
    let one = to_temporal_duration(&cx, arg(&args, 1)).await?;
    let two = to_temporal_duration(&cx, arg(&args, 2)).await?;
    let options = Opts::of(arg(&args, 3))?;
    let relative = relative_to(&cx, &options).await?;
    if one == two {
        return Ok(Value::Int(0));
    }
    let calendar_units = one.has_calendar_units() || two.has_calendar_units();
    let (a, b) = match relative {
        Some(Relative::Zoned(ns, zone, calendar)) if calendar_units || one.days != 0 || two.days != 0 => (zoned::add_zoned(ns, &zone, calendar, &one, Overflow::Constrain)?, zoned::add_zoned(ns, &zone, calendar, &two, Overflow::Constrain)?),
        Some(Relative::Plain(date, calendar)) if calendar_units => (end_of(date, calendar, &one)?, end_of(date, calendar, &two)?),
        None if calendar_units => return range("relativeTo is required for years, months or weeks"),
        _ => (one.time_ns_with_days(), two.time_ns_with_days()),
    };
    Ok(Value::Int(a.cmp(&b) as i32))
}

macro_rules! field_getter {
    ($name:ident, $field:ident) => {
        fn $name(args: &[Value], heap: &mut Heap) -> R<Value> {
            Ok(number_to_value(this_duration(heap, args)?.$field as f64))
        }
    };
}

field_getter!(years, years);
field_getter!(months, months);
field_getter!(weeks, weeks);
field_getter!(days, days);
field_getter!(hours, hours);
field_getter!(minutes, minutes);
field_getter!(seconds, seconds);
field_getter!(milliseconds, milliseconds);
field_getter!(microseconds, microseconds);
field_getter!(nanoseconds, nanoseconds);

fn sign(args: &[Value], heap: &mut Heap) -> R<Value> {
    Ok(Value::Int(this_duration(heap, args)?.sign()))
}

fn blank(args: &[Value], heap: &mut Heap) -> R<Value> {
    Ok(Value::Bool(this_duration(heap, args)?.sign() == 0))
}

async fn with(cx: Cx, args: Vec<Value>) -> R<Value> {
    let duration = this_duration(cx.heap(), &args)?;
    let partial = partial_record(&cx, &arg(&args, 1)).await?;
    let mut fields = duration.fields();
    for (slot, value) in fields.iter_mut().zip(partial) {
        if let Some(value) = value {
            *slot = value;
        }
    }
    Ok(create_duration(cx.heap(), Duration::new(fields)?))
}

fn negated(args: &[Value], heap: &mut Heap) -> R<Value> {
    let duration = this_duration(heap, args)?.negated();
    Ok(create_duration(heap, duration))
}

fn abs(args: &[Value], heap: &mut Heap) -> R<Value> {
    let duration = this_duration(heap, args)?;
    let duration = if duration.sign() < 0 { duration.negated() } else { duration };
    Ok(create_duration(heap, duration))
}

/// `AddDurations`.
async fn add_durations(cx: &Cx, args: &[Value], subtract: bool) -> R<Value> {
    let duration = this_duration(cx.heap(), args)?;
    let mut other = to_temporal_duration(cx, arg(args, 1)).await?;
    if subtract {
        other = other.negated();
    }
    let largest = duration.default_largest_unit().larger(other.default_largest_unit());
    if largest.is_calendar() {
        return range("years, months and weeks need a relativeTo");
    }
    let total = duration.time_ns_with_days() + other.time_ns_with_days();
    if total.abs() > MAX_TIME_DURATION {
        return range("duration is out of range");
    }
    let result = Duration::from_internal([0; 4], total, largest)?;
    Ok(create_duration(cx.heap(), result))
}

async fn add(cx: Cx, args: Vec<Value>) -> R<Value> {
    add_durations(&cx, &args, false).await
}

async fn subtract(cx: Cx, args: Vec<Value>) -> R<Value> {
    add_durations(&cx, &args, true).await
}

async fn round_duration(cx: Cx, args: Vec<Value>) -> R<Value> {
    let duration = this_duration(cx.heap(), &args)?;
    let options = Opts::of_unit_or_options(arg(&args, 1), "smallestUnit")?;
    let largest_option = validate_unit(options.unit(&cx, "largestUnit").await?, Group::DateTime, true)?;
    let relative = relative_to(&cx, &options).await?;
    let increment = options.rounding_increment(&cx).await?;
    let mode = options.rounding_mode(&cx, Mode::HalfExpand).await?;
    let smallest_option = validate_unit(options.unit(&cx, "smallestUnit").await?, Group::DateTime, false)?;
    let smallest_present = smallest_option.is_some();
    let smallest = smallest_option.flatten().unwrap_or(Unit::Nanosecond);
    let default_largest = duration.default_largest_unit().larger(smallest);
    let largest_present = largest_option.is_some();
    let largest = largest_option.flatten().unwrap_or(default_largest);
    if !smallest_present && !largest_present {
        return range("at least one of smallestUnit or largestUnit is required");
    }
    if largest.larger(smallest) != largest {
        return range("largestUnit must be larger than smallestUnit");
    }
    if let Some(maximum) = smallest.maximum_increment() {
        validate_increment(increment, maximum, false)?;
    }
    if increment > 1 && largest != smallest && smallest.is_date() {
        return range("roundingIncrement is not allowed here");
    }
    let result = match relative {
        Some(Relative::Zoned(ns, zone, calendar)) => {
            let target = zoned::add_zoned_balanced(ns, &zone, calendar, &duration)?;
            let internal = zoned::difference_with_rounding(ns, target, &zone, calendar, largest, increment, smallest, mode)?;
            Duration::from_internal(internal.date, internal.time, largest)?
        }
        Some(Relative::Plain(date, _)) if duration.sign() != 0 && !super::iso::datetime_within_limits(date, MIDNIGHT) => return range("relativeTo is outside the supported range"),
        Some(Relative::Plain(date, calendar)) => {
            let time = duration.time_ns();
            let (days_carried, rest) = Time::balance(time);
            let target_days = i128::from(duration.days) + days_carried;
            let target_date = calendar.date_add(date, [duration.years, duration.months, duration.weeks, target_days as i64], Overflow::Constrain)?;
            let internal = round::difference_with_rounding(date, MIDNIGHT, target_date, rest, calendar, largest, increment, smallest, mode)?;
            Duration::from_internal(internal.date, internal.time, largest)?
        }
        None => {
            if duration.has_calendar_units() || largest.is_calendar() || smallest.is_calendar() {
                return range("years, months and weeks need a relativeTo");
            }
            let rounded = round::round_to_increment(duration.time_ns_with_days(), smallest.ns() * increment, mode);
            if rounded.abs() > MAX_TIME_DURATION {
                return range("duration is out of range");
            }
            Duration::from_internal([0; 4], rounded, largest)?
        }
    };
    Ok(create_duration(cx.heap(), result))
}

async fn total(cx: Cx, args: Vec<Value>) -> R<Value> {
    let duration = this_duration(cx.heap(), &args)?;
    let options = Opts::of_unit_or_options(arg(&args, 1), "unit")?;
    let relative = relative_to(&cx, &options).await?;
    let unit = validate_unit(options.unit(&cx, "unit").await?, Group::DateTime, false)?;
    let Some(Some(unit)) = unit else { return range("unit is required") };
    let result = match relative {
        Some(Relative::Zoned(ns, zone, calendar)) => {
            let target = zoned::add_zoned_balanced(ns, &zone, calendar, &duration)?;
            zoned::total(ns, target, &zone, calendar, unit)?
        }
        Some(Relative::Plain(date, _)) if duration.sign() != 0 && !super::iso::datetime_within_limits(date, MIDNIGHT) => return range("relativeTo is outside the supported range"),
        Some(Relative::Plain(date, calendar)) => {
            let (days_carried, rest) = Time::balance(duration.time_ns());
            let target_days = i128::from(duration.days) + days_carried;
            let target_date = calendar.date_add(date, [duration.years, duration.months, duration.weeks, target_days as i64], Overflow::Constrain)?;
            let dest = i128::from(target_date.epoch_days()) * NS_PER_DAY + rest.as_ns();
            let origin = Origin { date, time: MIDNIGHT, calendar, zone: None };
            let internal = round::difference_iso_date_time(date, MIDNIGHT, target_date, rest, calendar, unit)?;
            round::total_relative_duration(internal, dest, &origin, unit)?
        }
        None => {
            if duration.has_calendar_units() || unit.is_calendar() {
                return range("years, months and weeks need a relativeTo");
            }
            round::total_of(duration.time_ns_with_days(), unit)
        }
    };
    Ok(number_to_value(result))
}

async fn to_string(cx: Cx, args: Vec<Value>) -> R<Value> {
    let duration = this_duration(cx.heap(), &args)?;
    let options = Opts::of(arg(&args, 1))?;
    let digits = options.fractional_digits(&cx).await?;
    let mode = options.rounding_mode(&cx, Mode::Trunc).await?;
    let smallest = validate_unit(options.unit(&cx, "smallestUnit").await?, Group::Time, false)?.flatten();
    if matches!(smallest, Some(Unit::Hour | Unit::Minute)) {
        return range("smallestUnit must be second or smaller");
    }
    let precision = super::options::seconds_precision(smallest, digits);
    let mut duration = duration;
    if precision.unit != Unit::Nanosecond || precision.increment != 1 {
        let internal = Internal::from_duration(&duration);
        let rounded = round::round_to_increment(internal.time, precision.unit.ns() * precision.increment, mode);
        if rounded.abs() > MAX_TIME_DURATION {
            return range("duration is out of range");
        }
        let largest = duration.default_largest_unit().larger(Unit::Second);
        duration = Duration::from_internal(internal.date, rounded, largest)?;
    }
    Ok(Value::String(JsStr::from(duration_text(&duration, precision.digits))))
}

async fn to_locale_string(cx: Cx, args: Vec<Value>) -> R<Value> {
    locale::format(cx, args, DURATION).await
}

fn to_json(args: &[Value], heap: &mut Heap) -> R<Value> {
    let duration = this_duration(heap, args)?;
    Ok(Value::String(JsStr::from(duration_text(&duration, None))))
}

fn value_of(_: &[Value], _: &mut Heap) -> R<Value> {
    type_error("Temporal objects cannot be compared with valueOf")
}
