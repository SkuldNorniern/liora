//! `Temporal.ZonedDateTime`.
use super::arith::{Duration, MIDNIGHT, Time, Unit};
use super::calendar::{Calendar, Fields};
use super::coerce::{self, calendar_with_iso_default, is_object, prepare_calendar_fields, time_from_fields, to_calendar_identifier, to_temporal_time};
use super::cx::{Cx, R, range, type_error};
use super::duration::{create_duration, to_temporal_duration};
use super::format::{calendar_annotation, date_text, offset_text, time_text};
use super::instant::{create_instant, to_big_int};
use super::locale;
use super::iso;
use super::options::{Group, Opts, ShowCalendar, difference_settings, seconds_precision, validate_increment, validate_unit};
use super::parse::{self, Goal};
use super::plain_date::{arg, create_date};
use super::plain_date_time::{create_date_time, round_iso_date_time};
use super::plain_time::create_time;
use super::round::{self, Mode};
use super::zone::{self, TimeZone};
use super::zoned::{self, Behaviour, Disambiguation, Matching, OffsetOption};
use super::{Def, Record, ZONED_DATE_TIME, create, def, initialize, this_record};
use crate::runtime::builtins::number_to_value;
use crate::runtime::{Heap, JsStr, Value};

pub static DEFS: &[Def] = &[
    def!(ctor ZONED_DATE_TIME, 2, new construct),
    def!(static ZONED_DATE_TIME, "from", 1, task from),
    def!(static ZONED_DATE_TIME, "compare", 2, task compare),
    def!(get ZONED_DATE_TIME, "calendarId", sync calendar_id),
    def!(get ZONED_DATE_TIME, "timeZoneId", sync time_zone_id),
    def!(get ZONED_DATE_TIME, "era", sync era),
    def!(get ZONED_DATE_TIME, "eraYear", sync era_year),
    def!(get ZONED_DATE_TIME, "year", sync year),
    def!(get ZONED_DATE_TIME, "month", sync month),
    def!(get ZONED_DATE_TIME, "monthCode", sync month_code),
    def!(get ZONED_DATE_TIME, "day", sync day),
    def!(get ZONED_DATE_TIME, "hour", sync hour),
    def!(get ZONED_DATE_TIME, "minute", sync minute),
    def!(get ZONED_DATE_TIME, "second", sync second),
    def!(get ZONED_DATE_TIME, "millisecond", sync millisecond),
    def!(get ZONED_DATE_TIME, "microsecond", sync microsecond),
    def!(get ZONED_DATE_TIME, "nanosecond", sync nanosecond),
    def!(get ZONED_DATE_TIME, "epochMilliseconds", sync epoch_milliseconds),
    def!(get ZONED_DATE_TIME, "epochNanoseconds", sync epoch_nanoseconds),
    def!(get ZONED_DATE_TIME, "dayOfWeek", sync day_of_week),
    def!(get ZONED_DATE_TIME, "dayOfYear", sync day_of_year),
    def!(get ZONED_DATE_TIME, "weekOfYear", sync week_of_year),
    def!(get ZONED_DATE_TIME, "yearOfWeek", sync year_of_week),
    def!(get ZONED_DATE_TIME, "hoursInDay", sync hours_in_day),
    def!(get ZONED_DATE_TIME, "daysInWeek", sync days_in_week),
    def!(get ZONED_DATE_TIME, "daysInMonth", sync days_in_month),
    def!(get ZONED_DATE_TIME, "daysInYear", sync days_in_year),
    def!(get ZONED_DATE_TIME, "monthsInYear", sync months_in_year),
    def!(get ZONED_DATE_TIME, "inLeapYear", sync in_leap_year),
    def!(get ZONED_DATE_TIME, "offsetNanoseconds", sync offset_nanoseconds),
    def!(get ZONED_DATE_TIME, "offset", sync offset),
    def!(method ZONED_DATE_TIME, "with", 1, task with),
    def!(method ZONED_DATE_TIME, "withPlainTime", 0, task with_plain_time),
    def!(method ZONED_DATE_TIME, "withTimeZone", 1, task with_time_zone),
    def!(method ZONED_DATE_TIME, "withCalendar", 1, task with_calendar),
    def!(method ZONED_DATE_TIME, "add", 1, task add),
    def!(method ZONED_DATE_TIME, "subtract", 1, task subtract),
    def!(method ZONED_DATE_TIME, "until", 1, task until),
    def!(method ZONED_DATE_TIME, "since", 1, task since),
    def!(method ZONED_DATE_TIME, "round", 1, task round_zoned),
    def!(method ZONED_DATE_TIME, "equals", 1, task equals),
    def!(method ZONED_DATE_TIME, "toString", 0, task to_string),
    def!(method ZONED_DATE_TIME, "toLocaleString", 0, task to_locale_string),
    def!(method ZONED_DATE_TIME, "toJSON", 0, sync to_json),
    def!(method ZONED_DATE_TIME, "valueOf", 0, sync value_of),
    def!(method ZONED_DATE_TIME, "startOfDay", 0, sync start_of_day),
    def!(method ZONED_DATE_TIME, "getTimeZoneTransition", 1, task get_time_zone_transition),
    def!(method ZONED_DATE_TIME, "toInstant", 0, sync to_instant),
    def!(method ZONED_DATE_TIME, "toPlainDate", 0, sync to_plain_date),
    def!(method ZONED_DATE_TIME, "toPlainTime", 0, sync to_plain_time),
    def!(method ZONED_DATE_TIME, "toPlainDateTime", 0, sync to_plain_date_time),
];

pub fn this_zoned(heap: &Heap, args: &[Value]) -> R<(i128, TimeZone, Calendar)> {
    match this_record(heap, args, ZONED_DATE_TIME)? {
        Record::Zoned(ns, zone, calendar) => Ok((ns, zone, calendar)),
        _ => unreachable!(),
    }
}

pub fn create_zoned(heap: &mut Heap, ns: i128, zone: TimeZone, calendar: Calendar) -> R<Value> {
    if !zoned::is_valid_epoch(ns) {
        return range("epoch nanoseconds are outside the supported range");
    }
    Ok(create(heap, ZONED_DATE_TIME, Record::Zoned(ns, zone, calendar)))
}

async fn construct(cx: Cx, args: Vec<Value>) -> R<Value> {
    let ns = to_big_int(&cx, arg(&args, 1)).await?;
    let Value::String(text) = arg(&args, 2) else { return type_error("timeZone must be a string") };
    let calendar = match args.get(3) {
        None | Some(Value::Undefined) => Calendar::Iso8601,
        Some(Value::String(id)) => Calendar::parse(id.as_str())?,
        Some(_) => return type_error("calendar must be a string"),
    };
    let zone = zone::parse_identifier(text.as_str())?;
    if !zoned::is_valid_epoch(ns) {
        return range("epoch nanoseconds are outside the supported range");
    }
    Ok(initialize(cx.heap(), &args[0], Record::Zoned(ns, zone, calendar)))
}

async fn disambiguation_option(cx: &Cx, options: &Opts) -> R<Disambiguation> {
    let text = options.string(cx, "disambiguation", &["compatible", "earlier", "later", "reject"]).await?;
    Ok(Disambiguation::parse(text.as_deref()))
}

async fn offset_option(cx: &Cx, options: &Opts, default: OffsetOption) -> R<OffsetOption> {
    let text = options.string(cx, "offset", &["use", "prefer", "ignore", "reject"]).await?;
    Ok(OffsetOption::parse(text.as_deref(), default))
}

fn offset_matching(offset_ns: i64) -> Matching {
    if offset_ns % 60_000_000_000 == 0 { Matching::Minutes } else { Matching::Exactly }
}

/// `ToTemporalZonedDateTime`.
pub async fn to_temporal_zoned_date_time(cx: &Cx, item: Value, options: Value) -> R<(i128, TimeZone, Calendar)> {
    if is_object(&item) {
        if let Some(Record::Zoned(ns, zone, calendar)) = super::record(cx.heap(), &item) {
            let options = Opts::of(options)?;
            disambiguation_option(cx, &options).await?;
            offset_option(cx, &options, OffsetOption::Reject).await?;
            options.overflow(cx).await?;
            return Ok((ns, zone, calendar));
        }
        let calendar = calendar_with_iso_default(cx, &item).await?;
        let names = calendar.names_with(super::calendar::Kind::Date, &["hour", "microsecond", "millisecond", "minute", "nanosecond", "offset", "second", "timeZone"]);
        let fields = prepare_calendar_fields(cx, &item, &names, &["timeZone"], false).await?;
        let Some(zone_text) = &fields.time_zone else { return type_error("timeZone is required") };
        let zone = zone::parse_identifier(zone_text)?;
        let options = Opts::of(options)?;
        let disambiguation = disambiguation_option(cx, &options).await?;
        let offset = offset_option(cx, &options, OffsetOption::Reject).await?;
        let overflow = options.overflow(cx).await?;
        let date = calendar.date_from_fields(&fields, overflow)?;
        let time = time_from_fields(&fields, overflow)?;
        let (behaviour, matching) = match fields.offset.as_deref().and_then(parse::parse_offset_ns) {
            Some(ns) => (Behaviour::Option(ns), offset_matching(ns)),
            None => (Behaviour::Wall, Matching::Exactly),
        };
        let ns = zoned::interpret(date, time, behaviour, &zone, disambiguation, offset, matching)?;
        return Ok((ns, zone, calendar));
    }
    let Value::String(text) = &item else { return type_error("zoned date-time must be an object or a string") };
    let parsed = parse::parse_iso_date_time(text.as_str(), Goal::ZonedDateTime)?;
    let Some(zone_name) = &parsed.time_zone else { return range("zoned date-time string needs a time zone") };
    let zone = zone::parse_identifier(zone_name)?;
    let calendar = match &parsed.calendar {
        Some(id) => Calendar::parse(id)?,
        None => Calendar::Iso8601,
    };
    let options = Opts::of(options)?;
    let disambiguation = disambiguation_option(cx, &options).await?;
    let offset = offset_option(cx, &options, OffsetOption::Reject).await?;
    options.overflow(cx).await?;
    let (date, time) = (parsed.date(), parsed.time.unwrap_or(MIDNIGHT));
    let (behaviour, matching) = if parsed.utc {
        (Behaviour::Exact, Matching::Exactly)
    } else {
        match parsed.offset_ns {
            Some(ns) => (Behaviour::Option(ns), offset_matching(ns)),
            None => (Behaviour::Wall, Matching::Exactly),
        }
    };
    let ns = zoned::interpret(date, time, behaviour, &zone, disambiguation, offset, matching)?;
    Ok((ns, zone, calendar))
}

async fn from(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (ns, zone, calendar) = to_temporal_zoned_date_time(&cx, arg(&args, 1), arg(&args, 2)).await?;
    create_zoned(cx.heap(), ns, zone, calendar)
}

async fn compare(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (one, ..) = to_temporal_zoned_date_time(&cx, arg(&args, 1), Value::Undefined).await?;
    let (two, ..) = to_temporal_zoned_date_time(&cx, arg(&args, 2), Value::Undefined).await?;
    Ok(Value::Int(one.cmp(&two) as i32))
}

fn calendar_id(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (_, _, calendar) = this_zoned(heap, args)?;
    Ok(Value::String(JsStr::from(calendar.id())))
}

fn time_zone_id(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (_, zone, _) = this_zoned(heap, args)?;
    Ok(Value::String(JsStr::from(zone.id())))
}

macro_rules! getter {
    ($name:ident, |$date:ident, $time:ident, $calendar:ident| $body:expr) => {
        fn $name(args: &[Value], heap: &mut Heap) -> R<Value> {
            let (ns, zone, $calendar) = this_zoned(heap, args)?;
            let ($date, $time) = zoned::date_time_for(&zone, ns);
            let _ = (&$date, &$time, &$calendar);
            Ok($body)
        }
    };
}

getter!(year, |date, _t, calendar| number_to_value(calendar.year(date) as f64));
getter!(era, |date, _t, calendar| calendar.era_value(date));
getter!(era_year, |date, _t, calendar| calendar.era_year_value(date));
getter!(month, |date, _t, calendar| Value::Int(calendar.month(date) as i32));
getter!(month_code, |date, _t, calendar| Value::String(JsStr::from(calendar.month_code(date))));
getter!(day, |date, _t, calendar| Value::Int(calendar.day(date) as i32));
getter!(hour, |_d, time, _c| Value::Int(time.hour.into()));
getter!(minute, |_d, time, _c| Value::Int(time.minute.into()));
getter!(second, |_d, time, _c| Value::Int(time.second.into()));
getter!(millisecond, |_d, time, _c| Value::Int(time.millisecond.into()));
getter!(microsecond, |_d, time, _c| Value::Int(time.microsecond.into()));
getter!(nanosecond, |_d, time, _c| Value::Int(time.nanosecond.into()));
getter!(day_of_week, |date, _t, _c| Value::Int(date.day_of_week() as i32));
getter!(day_of_year, |date, _t, calendar| Value::Int(calendar.day_of_year(date) as i32));
getter!(week_of_year, |date, _t, calendar| calendar.week_of_year(date).map_or(Value::Undefined, |week| Value::Int(week.0 as i32)));
getter!(year_of_week, |date, _t, calendar| calendar.week_of_year(date).map_or(Value::Undefined, |week| number_to_value(week.1 as f64)));
getter!(days_in_week, |_d, _t, _c| Value::Int(7));
getter!(days_in_month, |date, _t, calendar| Value::Int(calendar.days_in_month(date) as i32));
getter!(days_in_year, |date, _t, calendar| Value::Int(calendar.days_in_year(date) as i32));
getter!(months_in_year, |date, _t, calendar| Value::Int(calendar.months_in_year(date) as i32));
getter!(in_leap_year, |date, _t, calendar| Value::Bool(calendar.in_leap_year(date)));

fn epoch_milliseconds(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (ns, ..) = this_zoned(heap, args)?;
    Ok(number_to_value(ns.div_euclid(1_000_000) as f64))
}

fn epoch_nanoseconds(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (ns, ..) = this_zoned(heap, args)?;
    Ok(Value::BigInt(JsStr::from(ns.to_string())))
}

fn offset_nanoseconds(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (ns, zone, _) = this_zoned(heap, args)?;
    Ok(number_to_value(zone.offset_ns_at(ns) as f64))
}

fn offset(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (ns, zone, _) = this_zoned(heap, args)?;
    Ok(Value::String(JsStr::from(offset_text(zone.offset_ns_at(ns), false))))
}

fn hours_in_day(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (ns, zone, _) = this_zoned(heap, args)?;
    let (date, _) = zoned::date_time_for(&zone, ns);
    let start = zoned::start_of_day(&zone, date)?;
    let next = zoned::start_of_day(&zone, iso::from_epoch_days(date.epoch_days() + 1))?;
    Ok(number_to_value(round::exact_ratio(next - start, 3_600_000_000_000)))
}

fn merge_time(fields: &mut Fields, time: Time) {
    fields.time = [time.hour.into(), time.minute.into(), time.second.into(), time.millisecond.into(), time.microsecond.into(), time.nanosecond.into()].map(Some);
}

async fn with(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (ns, zone, calendar) = this_zoned(cx.heap(), &args)?;
    let like = arg(&args, 1);
    if !coerce::is_partial_temporal_object(&cx, &like).await? {
        return type_error("argument must be an object with date-time fields");
    }
    let offset_ns = zone.offset_ns_at(ns);
    let (date, time) = zoned::date_time_for(&zone, ns);
    let mut base = calendar.to_fields(date);
    merge_time(&mut base, time);
    base.offset = Some(offset_text(offset_ns, false));
    let names = calendar.names_with(super::calendar::Kind::Date, &["hour", "microsecond", "millisecond", "minute", "nanosecond", "offset", "second"]);
    let partial = prepare_calendar_fields(&cx, &like, &names, &[], true).await?;
    let merged = calendar.merge_fields(&base, &partial);
    let options = Opts::of(arg(&args, 2))?;
    let disambiguation = disambiguation_option(&cx, &options).await?;
    let offset = offset_option(&cx, &options, OffsetOption::Prefer).await?;
    let overflow = options.overflow(&cx).await?;
    let result_date = calendar.date_from_fields(&merged, overflow)?;
    let result_time = time_from_fields(&merged, overflow)?;
    let new_offset = merged.offset.as_deref().and_then(parse::parse_offset_ns).unwrap_or(offset_ns);
    let result = zoned::interpret(result_date, result_time, Behaviour::Option(new_offset), &zone, disambiguation, offset, Matching::Exactly)?;
    create_zoned(cx.heap(), result, zone, calendar)
}

async fn with_plain_time(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (ns, zone, calendar) = this_zoned(cx.heap(), &args)?;
    let (date, _) = zoned::date_time_for(&zone, ns);
    let result = match arg(&args, 1) {
        Value::Undefined => zoned::start_of_day(&zone, date)?,
        item => {
            let time = to_temporal_time(&cx, item, Value::Undefined).await?;
            zoned::epoch_ns_for(&zone, date, time, Disambiguation::Compatible)?
        }
    };
    create_zoned(cx.heap(), result, zone, calendar)
}

async fn with_time_zone(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (ns, _, calendar) = this_zoned(cx.heap(), &args)?;
    let zone = zone::to_time_zone_identifier(cx.heap(), &arg(&args, 1))?;
    create_zoned(cx.heap(), ns, zone, calendar)
}

async fn with_calendar(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (ns, zone, _) = this_zoned(cx.heap(), &args)?;
    let calendar = to_calendar_identifier(&cx, &arg(&args, 1))?;
    create_zoned(cx.heap(), ns, zone, calendar)
}

async fn add_duration(cx: &Cx, args: &[Value], subtract: bool) -> R<Value> {
    let (ns, zone, calendar) = this_zoned(cx.heap(), args)?;
    let mut duration = to_temporal_duration(cx, arg(args, 1)).await?;
    if subtract {
        duration = duration.negated();
    }
    let overflow = Opts::of(arg(args, 2))?.overflow(cx).await?;
    let result = zoned::add_zoned(ns, &zone, calendar, &duration, overflow)?;
    create_zoned(cx.heap(), result, zone, calendar)
}

async fn add(cx: Cx, args: Vec<Value>) -> R<Value> {
    add_duration(&cx, &args, false).await
}

async fn subtract(cx: Cx, args: Vec<Value>) -> R<Value> {
    add_duration(&cx, &args, true).await
}

async fn difference(cx: &Cx, args: &[Value], since: bool) -> R<Value> {
    let (ns, zone, calendar) = this_zoned(cx.heap(), args)?;
    let (other, other_zone, other_calendar) = to_temporal_zoned_date_time(cx, arg(args, 1), Value::Undefined).await?;
    if calendar != other_calendar {
        return range("calendars must match");
    }
    let options = Opts::of(arg(args, 2))?;
    let settings = difference_settings(cx, since, &options, Group::DateTime, &[], Unit::Nanosecond, Unit::Hour).await?;
    if settings.largest.is_date() && zone != other_zone {
        return range("time zones must match to measure in days or larger units");
    }
    let internal = if ns == other { round::Internal { date: [0; 4], time: 0 } } else { zoned::difference_with_rounding(ns, other, &zone, calendar, settings.largest, settings.increment, settings.smallest, settings.mode)? };
    let mut result = Duration::from_internal(internal.date, internal.time, settings.largest)?;
    if since {
        result = result.negated();
    }
    Ok(create_duration(cx.heap(), result))
}

async fn until(cx: Cx, args: Vec<Value>) -> R<Value> {
    difference(&cx, &args, false).await
}

async fn since(cx: Cx, args: Vec<Value>) -> R<Value> {
    difference(&cx, &args, true).await
}

async fn round_zoned(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (ns, zone, calendar) = this_zoned(cx.heap(), &args)?;
    let options = Opts::of_unit_or_options(arg(&args, 1), "smallestUnit")?;
    let increment = options.rounding_increment(&cx).await?;
    let mode = options.rounding_mode(&cx, Mode::HalfExpand).await?;
    let unit = options.unit(&cx, "smallestUnit").await?;
    let smallest = match unit {
        Some(Some(Unit::Day)) => Unit::Day,
        other => match validate_unit(other, Group::Time, false)? {
            Some(Some(unit)) => unit,
            _ => return range("smallestUnit is required"),
        },
    };
    let (maximum, inclusive) = if smallest == Unit::Day { (1, true) } else { (smallest.maximum_increment().unwrap_or(1), false) };
    validate_increment(increment, maximum, inclusive)?;
    if smallest == Unit::Nanosecond && increment == 1 {
        return create_zoned(cx.heap(), ns, zone, calendar);
    }
    let (date, time) = zoned::date_time_for(&zone, ns);
    let result = if smallest == Unit::Day {
        let start = zoned::start_of_day(&zone, date)?;
        let end = zoned::start_of_day(&zone, iso::from_epoch_days(date.epoch_days() + 1))?;
        let length = end - start;
        if length <= 0 {
            return range("the day has no length in this time zone");
        }
        start + round::round_to_increment(ns - start, length, mode)
    } else {
        let (rounded_date, rounded_time) = round_iso_date_time(date, time, increment, smallest, mode)?;
        zoned::interpret(rounded_date, rounded_time, Behaviour::Option(zone.offset_ns_at(ns)), &zone, Disambiguation::Compatible, OffsetOption::Prefer, Matching::Exactly)?
    };
    create_zoned(cx.heap(), result, zone, calendar)
}

async fn equals(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (ns, zone, calendar) = this_zoned(cx.heap(), &args)?;
    let (other, other_zone, other_calendar) = to_temporal_zoned_date_time(&cx, arg(&args, 1), Value::Undefined).await?;
    Ok(Value::Bool(ns == other && zone == other_zone && calendar == other_calendar))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Show {
    Auto,
    Never,
    Critical,
}

pub fn zoned_text(ns: i128, zone: &TimeZone, calendar: Calendar, show_calendar: ShowCalendar, show_offset: bool, show_zone: Option<bool>, minutes_only: bool, digits: Option<u8>) -> R<String> {
    let offset_ns = zone.offset_ns_at(ns);
    let local = ns + i128::from(offset_ns);
    let date = iso::from_epoch_days(local.div_euclid(super::iso::NS_PER_DAY) as i64);
    let time = Time::from_ns(local.rem_euclid(super::iso::NS_PER_DAY));
    let mut text = format!("{}T{}", date_text(date), time_text(time, minutes_only, digits));
    if show_offset {
        text.push_str(&offset_text(round::round_to_increment(i128::from(offset_ns), 60_000_000_000, Mode::HalfExpand) as i64, true));
    }
    if let Some(critical) = show_zone {
        text.push_str(if critical { "[!" } else { "[" });
        text.push_str(&zone.id());
        text.push(']');
    }
    text.push_str(&calendar_annotation(calendar, show_calendar));
    Ok(text)
}

async fn to_string(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (ns, zone, calendar) = this_zoned(cx.heap(), &args)?;
    let options = Opts::of(arg(&args, 1))?;
    let show_calendar = options.show_calendar(&cx).await?;
    let digits = options.fractional_digits(&cx).await?;
    let show_offset = match options.string(&cx, "offset", &["auto", "never"]).await?.as_deref() {
        Some("never") => Show::Never,
        _ => Show::Auto,
    };
    let mode = options.rounding_mode(&cx, Mode::Trunc).await?;
    let smallest = options.unit(&cx, "smallestUnit").await?;
    let show_zone = match options.string(&cx, "timeZoneName", &["auto", "never", "critical"]).await?.as_deref() {
        Some("never") => Show::Never,
        Some("critical") => Show::Critical,
        _ => Show::Auto,
    };
    let smallest = validate_unit(smallest, Group::Time, false)?.flatten();
    if smallest == Some(Unit::Hour) {
        return range("smallestUnit must be minute or smaller");
    }
    let precision = seconds_precision(smallest, digits);
    let rounded = round::round_as_if_positive(ns, precision.unit.ns() * precision.increment, mode);
    if !zoned::is_valid_epoch(rounded) {
        return range("epoch nanoseconds are outside the supported range");
    }
    let zone_flag = match show_zone {
        Show::Never => None,
        Show::Auto => Some(false),
        Show::Critical => Some(true),
    };
    let text = zoned_text(rounded, &zone, calendar, show_calendar, show_offset == Show::Auto, zone_flag, precision.unit == Unit::Minute, precision.digits)?;
    Ok(Value::String(JsStr::from(text)))
}

fn json_text(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (ns, zone, calendar) = this_zoned(heap, args)?;
    Ok(Value::String(JsStr::from(zoned_text(ns, &zone, calendar, ShowCalendar::Auto, true, Some(false), false, None)?)))
}

fn to_json(args: &[Value], heap: &mut Heap) -> R<Value> {
    json_text(args, heap)
}

fn value_of(_: &[Value], _: &mut Heap) -> R<Value> {
    type_error("Temporal objects cannot be compared with valueOf")
}

fn start_of_day(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (ns, zone, calendar) = this_zoned(heap, args)?;
    let (date, _) = zoned::date_time_for(&zone, ns);
    let start = zoned::start_of_day(&zone, date)?;
    create_zoned(heap, start, zone, calendar)
}

async fn get_time_zone_transition(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (ns, zone, calendar) = this_zoned(cx.heap(), &args)?;
    let direction = match arg(&args, 1) {
        Value::String(text) => text.as_str().to_string(),
        Value::Undefined => return type_error("direction is required"),
        other => {
            let options = Opts::of(other)?;
            match options.string(&cx, "direction", &["next", "previous"]).await? {
                Some(text) => text,
                None => return range("direction is required"),
            }
        }
    };
    let found = match direction.as_str() {
        "next" => zone.next_transition(ns),
        "previous" => zone.previous_transition(ns),
        _ => return range("direction must be next or previous"),
    };
    match found {
        Some(at) if zoned::is_valid_epoch(at) => create_zoned(cx.heap(), at, zone, calendar),
        _ => Ok(Value::Null),
    }
}

fn to_instant(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (ns, ..) = this_zoned(heap, args)?;
    create_instant(heap, ns)
}

fn to_plain_date(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (ns, zone, calendar) = this_zoned(heap, args)?;
    let (date, _) = zoned::date_time_for(&zone, ns);
    create_date(heap, date, calendar)
}

fn to_plain_time(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (ns, zone, _) = this_zoned(heap, args)?;
    let (_, time) = zoned::date_time_for(&zone, ns);
    Ok(create_time(heap, time))
}

fn to_plain_date_time(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (ns, zone, calendar) = this_zoned(heap, args)?;
    let (date, time) = zoned::date_time_for(&zone, ns);
    create_date_time(heap, date, time, calendar)
}

async fn to_locale_string(cx: Cx, args: Vec<Value>) -> R<Value> {
    locale::format(cx, args, ZONED_DATE_TIME).await
}
