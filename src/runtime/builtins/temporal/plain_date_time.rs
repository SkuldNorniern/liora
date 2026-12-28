//! `Temporal.PlainDateTime`.
use super::arith::{Duration, MIDNIGHT, Time, Unit};
use super::calendar::{Calendar, Fields};
use super::coerce::{self, to_calendar_identifier, to_temporal_date_time, to_temporal_time};
use super::cx::{Cx, R, range, type_error};
use super::duration::{create_duration, to_temporal_duration};
use super::format::{calendar_annotation, date_text, time_text};
use super::locale;
use super::iso::{Date, Overflow, datetime_within_limits};
use super::options::{Group, Opts, ShowCalendar, difference_settings, narrow, string_precision, to_integer_with_truncation, validate_increment, validate_unit};
use super::plain_date::{arg, create_date};
use super::plain_time::create_time;
use super::round::{self, Mode};
use super::zone::to_time_zone_identifier;
use super::zoned;
use super::zoned_date_time::create_zoned;
use super::{Def, PLAIN_DATE_TIME, Record, create, def, initialize, this_record};
use crate::runtime::builtins::number_to_value;
use crate::runtime::{Heap, JsStr, Value};

pub static DEFS: &[Def] = &[
    def!(ctor PLAIN_DATE_TIME, 3, new construct),
    def!(static PLAIN_DATE_TIME, "from", 1, task from),
    def!(static PLAIN_DATE_TIME, "compare", 2, task compare),
    def!(get PLAIN_DATE_TIME, "calendarId", sync calendar_id),
    def!(get PLAIN_DATE_TIME, "era", sync era),
    def!(get PLAIN_DATE_TIME, "eraYear", sync era_year),
    def!(get PLAIN_DATE_TIME, "year", sync year),
    def!(get PLAIN_DATE_TIME, "month", sync month),
    def!(get PLAIN_DATE_TIME, "monthCode", sync month_code),
    def!(get PLAIN_DATE_TIME, "day", sync day),
    def!(get PLAIN_DATE_TIME, "hour", sync hour),
    def!(get PLAIN_DATE_TIME, "minute", sync minute),
    def!(get PLAIN_DATE_TIME, "second", sync second),
    def!(get PLAIN_DATE_TIME, "millisecond", sync millisecond),
    def!(get PLAIN_DATE_TIME, "microsecond", sync microsecond),
    def!(get PLAIN_DATE_TIME, "nanosecond", sync nanosecond),
    def!(get PLAIN_DATE_TIME, "dayOfWeek", sync day_of_week),
    def!(get PLAIN_DATE_TIME, "dayOfYear", sync day_of_year),
    def!(get PLAIN_DATE_TIME, "weekOfYear", sync week_of_year),
    def!(get PLAIN_DATE_TIME, "yearOfWeek", sync year_of_week),
    def!(get PLAIN_DATE_TIME, "daysInWeek", sync days_in_week),
    def!(get PLAIN_DATE_TIME, "daysInMonth", sync days_in_month),
    def!(get PLAIN_DATE_TIME, "daysInYear", sync days_in_year),
    def!(get PLAIN_DATE_TIME, "monthsInYear", sync months_in_year),
    def!(get PLAIN_DATE_TIME, "inLeapYear", sync in_leap_year),
    def!(method PLAIN_DATE_TIME, "with", 1, task with),
    def!(method PLAIN_DATE_TIME, "withPlainTime", 0, task with_plain_time),
    def!(method PLAIN_DATE_TIME, "withCalendar", 1, task with_calendar),
    def!(method PLAIN_DATE_TIME, "add", 1, task add),
    def!(method PLAIN_DATE_TIME, "subtract", 1, task subtract),
    def!(method PLAIN_DATE_TIME, "until", 1, task until),
    def!(method PLAIN_DATE_TIME, "since", 1, task since),
    def!(method PLAIN_DATE_TIME, "round", 1, task round_date_time),
    def!(method PLAIN_DATE_TIME, "equals", 1, task equals),
    def!(method PLAIN_DATE_TIME, "toString", 0, task to_string),
    def!(method PLAIN_DATE_TIME, "toLocaleString", 0, task to_locale_string),
    def!(method PLAIN_DATE_TIME, "toJSON", 0, sync to_json),
    def!(method PLAIN_DATE_TIME, "valueOf", 0, sync value_of),
    def!(method PLAIN_DATE_TIME, "toZonedDateTime", 1, task to_zoned_date_time),
    def!(method PLAIN_DATE_TIME, "toPlainDate", 0, sync to_plain_date),
    def!(method PLAIN_DATE_TIME, "toPlainTime", 0, sync to_plain_time),
];

fn this_date_time(heap: &Heap, args: &[Value]) -> R<(Date, Time, Calendar)> {
    match this_record(heap, args, PLAIN_DATE_TIME)? {
        Record::DateTime(date, time, calendar) => Ok((date, time, calendar)),
        _ => unreachable!(),
    }
}

pub fn create_date_time(heap: &mut Heap, date: Date, time: Time, calendar: Calendar) -> R<Value> {
    if !datetime_within_limits(date, time) {
        return range("date-time is outside the supported range");
    }
    Ok(create(heap, PLAIN_DATE_TIME, Record::DateTime(date, time, calendar)))
}

async fn construct(cx: Cx, args: Vec<Value>) -> R<Value> {
    let mut parts = [0f64; 9];
    for (index, part) in parts.iter_mut().enumerate() {
        let value = arg(&args, index + 1);
        if index < 3 || !matches!(value, Value::Undefined) {
            *part = to_integer_with_truncation(&cx, value).await?;
        }
    }
    let calendar = match args.get(10) {
        None | Some(Value::Undefined) => Calendar::Iso8601,
        Some(Value::String(id)) => Calendar::parse(id.as_str())?,
        Some(_) => return type_error("calendar must be a string"),
    };
    let [year, month, day, hour, minute, second, ms, us, ns] = parts.map(narrow);
    if !Date::is_valid(year, month, day) || year.abs() > 400_000 {
        return range("date is not valid");
    }
    let time = Time::regulate([hour, minute, second, ms, us, ns], true)?;
    let date = Date { year: year as i32, month: month as u8, day: day as u8 };
    if !datetime_within_limits(date, time) {
        return range("date-time is outside the supported range");
    }
    Ok(initialize(cx.heap(), &args[0], Record::DateTime(date, time, calendar)))
}

async fn from(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, time, calendar) = to_temporal_date_time(&cx, arg(&args, 1), arg(&args, 2)).await?;
    create_date_time(cx.heap(), date, time, calendar)
}

async fn compare(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date1, time1, _) = to_temporal_date_time(&cx, arg(&args, 1), Value::Undefined).await?;
    let (date2, time2, _) = to_temporal_date_time(&cx, arg(&args, 2), Value::Undefined).await?;
    Ok(Value::Int((date1, time1).cmp(&(date2, time2)) as i32))
}

fn calendar_id(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (_, _, calendar) = this_date_time(heap, args)?;
    Ok(Value::String(JsStr::from(calendar.id())))
}

macro_rules! getter {
    ($name:ident, |$date:ident, $time:ident, $calendar:ident| $body:expr) => {
        fn $name(args: &[Value], heap: &mut Heap) -> R<Value> {
            let ($date, $time, $calendar) = this_date_time(heap, args)?;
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

fn merge_time(fields: &mut Fields, time: Time) {
    fields.time = [time.hour.into(), time.minute.into(), time.second.into(), time.millisecond.into(), time.microsecond.into(), time.nanosecond.into()].map(Some);
}

async fn with(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, time, calendar) = this_date_time(cx.heap(), &args)?;
    let like = arg(&args, 1);
    if !coerce::is_partial_temporal_object(&cx, &like).await? {
        return type_error("argument must be an object with date-time fields");
    }
    let mut base = calendar.to_fields(date);
    merge_time(&mut base, time);
    let names = calendar.names_with(super::calendar::Kind::Date, &["hour", "microsecond", "millisecond", "minute", "nanosecond", "second"]);
    let partial = coerce::prepare_calendar_fields(&cx, &like, &names, &[], true).await?;
    let merged = calendar.merge_fields(&base, &partial);
    let overflow = Opts::of(arg(&args, 2))?.overflow(&cx).await?;
    let result_date = calendar.date_from_fields(&merged, overflow)?;
    let result_time = coerce::time_from_fields(&merged, overflow)?;
    create_date_time(cx.heap(), result_date, result_time, calendar)
}

async fn with_plain_time(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, _, calendar) = this_date_time(cx.heap(), &args)?;
    let time = match arg(&args, 1) {
        Value::Undefined => MIDNIGHT,
        item => to_temporal_time(&cx, item, Value::Undefined).await?,
    };
    create_date_time(cx.heap(), date, time, calendar)
}

async fn with_calendar(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, time, _) = this_date_time(cx.heap(), &args)?;
    let calendar = to_calendar_identifier(&cx, &arg(&args, 1))?;
    create_date_time(cx.heap(), date, time, calendar)
}

/// `AddDateTime`.
pub fn add_date_time(date: Date, time: Time, calendar: Calendar, duration: &Duration, overflow: Overflow) -> R<(Date, Time)> {
    let (carried, result_time) = Time::balance(time.as_ns() + duration.time_ns());
    let days = i128::from(duration.days) + carried;
    if days.abs() > i128::from(i64::MAX / 2) {
        return range("duration is out of range");
    }
    let result_date = calendar.date_add(date, [duration.years, duration.months, duration.weeks, days as i64], overflow)?;
    Ok((result_date, result_time))
}

async fn add_duration(cx: &Cx, args: &[Value], subtract: bool) -> R<Value> {
    let (date, time, calendar) = this_date_time(cx.heap(), args)?;
    let mut duration = to_temporal_duration(cx, arg(args, 1)).await?;
    if subtract {
        duration = duration.negated();
    }
    let overflow = Opts::of(arg(args, 2))?.overflow(cx).await?;
    let (result_date, result_time) = add_date_time(date, time, calendar, &duration, overflow)?;
    create_date_time(cx.heap(), result_date, result_time, calendar)
}

async fn add(cx: Cx, args: Vec<Value>) -> R<Value> {
    add_duration(&cx, &args, false).await
}

async fn subtract(cx: Cx, args: Vec<Value>) -> R<Value> {
    add_duration(&cx, &args, true).await
}

async fn difference(cx: &Cx, args: &[Value], since: bool) -> R<Value> {
    let (date, time, calendar) = this_date_time(cx.heap(), args)?;
    let (other_date, other_time, other_calendar) = to_temporal_date_time(cx, arg(args, 1), Value::Undefined).await?;
    if calendar != other_calendar {
        return range("calendars must match");
    }
    let options = Opts::of(arg(args, 2))?;
    let settings = difference_settings(cx, since, &options, Group::DateTime, &[], Unit::Nanosecond, Unit::Day).await?;
    let internal = round::difference_with_rounding(date, time, other_date, other_time, calendar, settings.largest, settings.increment, settings.smallest, settings.mode)?;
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

/// `RoundISODateTime`.
pub fn round_iso_date_time(date: Date, time: Time, increment: i128, unit: Unit, mode: Mode) -> R<(Date, Time)> {
    let (days, rounded) = round::round_time(time, increment, unit, mode);
    let balanced = Date::from_days(date.epoch_days() + days as i64)?;
    Ok((balanced, rounded))
}

async fn round_date_time(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, time, calendar) = this_date_time(cx.heap(), &args)?;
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
    let (result_date, result_time) = round_iso_date_time(date, time, increment, smallest, mode)?;
    create_date_time(cx.heap(), result_date, result_time, calendar)
}

async fn equals(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, time, calendar) = this_date_time(cx.heap(), &args)?;
    let (other_date, other_time, other_calendar) = to_temporal_date_time(&cx, arg(&args, 1), Value::Undefined).await?;
    Ok(Value::Bool(date == other_date && time == other_time && calendar == other_calendar))
}

pub fn date_time_string(date: Date, time: Time, calendar: Calendar, show: ShowCalendar, minutes_only: bool, digits: Option<u8>) -> String {
    format!("{}T{}{}", date_text(date), time_text(time, minutes_only, digits), calendar_annotation(calendar, show))
}

async fn to_string(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, time, calendar) = this_date_time(cx.heap(), &args)?;
    let options = Opts::of(arg(&args, 1))?;
    let show = options.show_calendar(&cx).await?;
    let (precision, mode) = string_precision(&cx, &options).await?;
    let (result_date, result_time) = round_iso_date_time(date, time, precision.increment, precision.unit, mode)?;
    if !datetime_within_limits(result_date, result_time) {
        return range("date-time is outside the supported range");
    }
    Ok(Value::String(JsStr::from(date_time_string(result_date, result_time, calendar, show, precision.unit == Unit::Minute, precision.digits))))
}

fn json_text(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (date, time, calendar) = this_date_time(heap, args)?;
    Ok(Value::String(JsStr::from(date_time_string(date, time, calendar, ShowCalendar::Auto, false, None))))
}

fn to_json(args: &[Value], heap: &mut Heap) -> R<Value> {
    json_text(args, heap)
}

fn value_of(_: &[Value], _: &mut Heap) -> R<Value> {
    type_error("Temporal objects cannot be compared with valueOf")
}

async fn to_zoned_date_time(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, time, calendar) = this_date_time(cx.heap(), &args)?;
    let zone = to_time_zone_identifier(cx.heap(), &arg(&args, 1))?;
    let options = Opts::of(arg(&args, 2))?;
    let text = options.string(&cx, "disambiguation", &["compatible", "earlier", "later", "reject"]).await?;
    let ns = zoned::epoch_ns_for(&zone, date, time, zoned::Disambiguation::parse(text.as_deref()))?;
    create_zoned(cx.heap(), ns, zone, calendar)
}

fn to_plain_date(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (date, _, calendar) = this_date_time(heap, args)?;
    create_date(heap, date, calendar)
}

fn to_plain_time(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (_, time, _) = this_date_time(heap, args)?;
    Ok(create_time(heap, time))
}

async fn to_locale_string(cx: Cx, args: Vec<Value>) -> R<Value> {
    locale::format(cx, args, PLAIN_DATE_TIME).await
}
