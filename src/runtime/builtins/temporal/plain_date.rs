//! `Temporal.PlainDate`.
use super::arith::{Duration, MIDNIGHT, Unit};
use super::calendar::{Calendar, Fields, Kind};
use super::coerce::{self, is_object, to_calendar_identifier, to_temporal_date, to_temporal_time};
use super::cx::{Cx, R, range, type_error};
use super::duration::to_temporal_duration;
use super::format::{calendar_annotation, date_text};
use super::locale;
use super::iso::{Date, DateUnit, NS_PER_DAY, Overflow, datetime_within_limits};
use super::options::{Group, Opts, ShowCalendar, difference_settings, narrow, to_integer_with_truncation};
use super::zone::to_time_zone_identifier;
use super::zoned;
use super::zoned_date_time::create_zoned;
use super::round::{Internal, Origin, round_relative_duration};
use super::{Def, PLAIN_DATE, PLAIN_DATE_TIME, PLAIN_MONTH_DAY, PLAIN_YEAR_MONTH, Record, create, def, initialize, this_record};
use crate::runtime::builtins::number_to_value;
use crate::runtime::{Heap, JsStr, Value};

pub static DEFS: &[Def] = &[
    def!(ctor PLAIN_DATE, 3, new construct),
    def!(static PLAIN_DATE, "from", 1, task from),
    def!(static PLAIN_DATE, "compare", 2, task compare),
    def!(get PLAIN_DATE, "calendarId", sync calendar_id),
    def!(get PLAIN_DATE, "era", sync era),
    def!(get PLAIN_DATE, "eraYear", sync era_year),
    def!(get PLAIN_DATE, "year", sync year),
    def!(get PLAIN_DATE, "month", sync month),
    def!(get PLAIN_DATE, "monthCode", sync month_code),
    def!(get PLAIN_DATE, "day", sync day),
    def!(get PLAIN_DATE, "dayOfWeek", sync day_of_week),
    def!(get PLAIN_DATE, "dayOfYear", sync day_of_year),
    def!(get PLAIN_DATE, "weekOfYear", sync week_of_year),
    def!(get PLAIN_DATE, "yearOfWeek", sync year_of_week),
    def!(get PLAIN_DATE, "daysInWeek", sync days_in_week),
    def!(get PLAIN_DATE, "daysInMonth", sync days_in_month),
    def!(get PLAIN_DATE, "daysInYear", sync days_in_year),
    def!(get PLAIN_DATE, "monthsInYear", sync months_in_year),
    def!(get PLAIN_DATE, "inLeapYear", sync in_leap_year),
    def!(method PLAIN_DATE, "toPlainYearMonth", 0, sync to_plain_year_month),
    def!(method PLAIN_DATE, "toPlainMonthDay", 0, sync to_plain_month_day),
    def!(method PLAIN_DATE, "add", 1, task add),
    def!(method PLAIN_DATE, "subtract", 1, task subtract),
    def!(method PLAIN_DATE, "with", 1, task with),
    def!(method PLAIN_DATE, "withCalendar", 1, task with_calendar),
    def!(method PLAIN_DATE, "until", 1, task until),
    def!(method PLAIN_DATE, "since", 1, task since),
    def!(method PLAIN_DATE, "equals", 1, task equals),
    def!(method PLAIN_DATE, "toPlainDateTime", 0, task to_plain_date_time),
    def!(method PLAIN_DATE, "toZonedDateTime", 1, task to_zoned_date_time),
    def!(method PLAIN_DATE, "toString", 0, task to_string),
    def!(method PLAIN_DATE, "toLocaleString", 0, task to_locale_string),
    def!(method PLAIN_DATE, "toJSON", 0, sync to_json),
    def!(method PLAIN_DATE, "valueOf", 0, sync value_of),
];

fn this_date(heap: &Heap, args: &[Value]) -> R<(Date, Calendar)> {
    match this_record(heap, args, PLAIN_DATE)? {
        Record::Date(date, calendar) => Ok((date, calendar)),
        _ => unreachable!(),
    }
}

pub fn create_date(heap: &mut Heap, date: Date, calendar: Calendar) -> R<Value> {
    if !date.within_limits() {
        return range("date is outside the supported range");
    }
    Ok(create(heap, PLAIN_DATE, Record::Date(date, calendar)))
}

async fn construct(cx: Cx, args: Vec<Value>) -> R<Value> {
    let mut parts = [0f64; 3];
    for (index, part) in parts.iter_mut().enumerate() {
        *part = to_integer_with_truncation(&cx, args.get(index + 1).cloned().unwrap_or(Value::Undefined)).await?;
    }
    let calendar = match args.get(4) {
        None | Some(Value::Undefined) => Calendar::Iso8601,
        Some(Value::String(id)) => Calendar::parse(id.as_str())?,
        Some(_) => return type_error("calendar must be a string"),
    };
    let [year, month, day] = parts.map(narrow);
    if !Date::is_valid(year, month, day) || year.abs() > 400_000 {
        return range("date is not valid");
    }
    let date = Date { year: year as i32, month: month as u8, day: day as u8 };
    if !date.within_limits() {
        return range("date is outside the supported range");
    }
    Ok(initialize(cx.heap(), &args[0], Record::Date(date, calendar)))
}

async fn from(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, calendar) = to_temporal_date(&cx, arg(&args, 1), arg(&args, 2)).await?;
    create_date(cx.heap(), date, calendar)
}

pub fn arg(args: &[Value], index: usize) -> Value {
    args.get(index).cloned().unwrap_or(Value::Undefined)
}

async fn compare(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (one, _) = to_temporal_date(&cx, arg(&args, 1), Value::Undefined).await?;
    let (two, _) = to_temporal_date(&cx, arg(&args, 2), Value::Undefined).await?;
    Ok(Value::Int(one.cmp(&two) as i32))
}

fn calendar_id(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (_, calendar) = this_date(heap, args)?;
    Ok(Value::String(JsStr::from(calendar.id())))
}

macro_rules! getter {
    ($name:ident, |$date:ident, $calendar:ident| $body:expr) => {
        fn $name(args: &[Value], heap: &mut Heap) -> R<Value> {
            let ($date, $calendar) = this_date(heap, args)?;
            let _ = (&$date, &$calendar);
            Ok($body)
        }
    };
}

getter!(year, |date, calendar| number_to_value(calendar.year(date) as f64));
getter!(era, |date, calendar| calendar.era_value(date));
getter!(era_year, |date, calendar| calendar.era_year_value(date));
getter!(month, |date, calendar| Value::Int(calendar.month(date) as i32));
getter!(month_code, |date, calendar| Value::String(JsStr::from(calendar.month_code(date))));
getter!(day, |date, calendar| Value::Int(calendar.day(date) as i32));
getter!(day_of_week, |date, _c| Value::Int(date.day_of_week() as i32));
getter!(day_of_year, |date, calendar| Value::Int(calendar.day_of_year(date) as i32));
getter!(week_of_year, |date, calendar| calendar.week_of_year(date).map_or(Value::Undefined, |week| Value::Int(week.0 as i32)));
getter!(year_of_week, |date, calendar| calendar.week_of_year(date).map_or(Value::Undefined, |week| number_to_value(week.1 as f64)));
getter!(days_in_week, |date, _c| Value::Int(7));
getter!(days_in_month, |date, calendar| Value::Int(calendar.days_in_month(date) as i32));
getter!(days_in_year, |date, calendar| Value::Int(calendar.days_in_year(date) as i32));
getter!(months_in_year, |date, calendar| Value::Int(calendar.months_in_year(date) as i32));
getter!(in_leap_year, |date, calendar| Value::Bool(calendar.in_leap_year(date)));

fn to_plain_year_month(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (date, calendar) = this_date(heap, args)?;
    let fields = Fields { year: Some(calendar.year(date)), month_code: Some(calendar.month_code(date)), ..Fields::default() };
    let result = calendar.year_month_from_fields(&fields, Overflow::Constrain)?;
    Ok(create(heap, PLAIN_YEAR_MONTH, Record::YearMonth(result, calendar)))
}

fn to_plain_month_day(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (date, calendar) = this_date(heap, args)?;
    let fields = Fields { month_code: Some(calendar.month_code(date)), day: Some(calendar.day(date)), ..Fields::default() };
    let result = calendar.month_day_from_fields(&fields, Overflow::Constrain)?;
    Ok(create(heap, PLAIN_MONTH_DAY, Record::MonthDay(result, calendar)))
}

/// `AddDurationToDate`.
async fn add_duration(cx: &Cx, args: &[Value], subtract: bool) -> R<Value> {
    let (date, calendar) = this_date(cx.heap(), args)?;
    let mut duration = to_temporal_duration(cx, arg(args, 1)).await?;
    if subtract {
        duration = duration.negated();
    }
    let overflow = Opts::of(arg(args, 2))?.overflow(cx).await?;
    let days = i128::from(duration.days) + duration.time_ns() / NS_PER_DAY;
    if days.abs() > i128::from(i64::MAX / 2) {
        return range("duration is out of range");
    }
    let result = calendar.date_add(date, [duration.years, duration.months, duration.weeks, days as i64], overflow)?;
    create_date(cx.heap(), result, calendar)
}

async fn add(cx: Cx, args: Vec<Value>) -> R<Value> {
    add_duration(&cx, &args, false).await
}

async fn subtract(cx: Cx, args: Vec<Value>) -> R<Value> {
    add_duration(&cx, &args, true).await
}

async fn with(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, calendar) = this_date(cx.heap(), &args)?;
    let like = arg(&args, 1);
    if !coerce::is_partial_temporal_object(&cx, &like).await? {
        return type_error("argument must be an object with date fields");
    }
    let base = calendar.to_fields(date);
    let partial = coerce::prepare_calendar_fields(&cx, &like, calendar.field_names(Kind::Date), &[], true).await?;
    let merged = calendar.merge_fields(&base, &partial);
    let overflow = Opts::of(arg(&args, 2))?.overflow(&cx).await?;
    let result = calendar.date_from_fields(&merged, overflow)?;
    create_date(cx.heap(), result, calendar)
}

async fn with_calendar(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, _) = this_date(cx.heap(), &args)?;
    let calendar = to_calendar_identifier(&cx, &arg(&args, 1))?;
    create_date(cx.heap(), date, calendar)
}

/// `DifferenceTemporalPlainDate`.
async fn difference(cx: &Cx, args: &[Value], since: bool) -> R<Value> {
    let (date, calendar) = this_date(cx.heap(), args)?;
    let (other, other_calendar) = to_temporal_date(cx, arg(args, 1), Value::Undefined).await?;
    if calendar != other_calendar {
        return range("calendars must match");
    }
    let options = Opts::of(arg(args, 2))?;
    let settings = difference_settings(cx, since, &options, Group::Date, &[], Unit::Day, Unit::Day).await?;
    if date == other {
        return Ok(create(cx.heap(), super::DURATION, Record::Duration(Duration::default())));
    }
    let largest = match settings.largest {
        Unit::Year => DateUnit::Year,
        Unit::Month => DateUnit::Month,
        Unit::Week => DateUnit::Week,
        _ => DateUnit::Day,
    };
    let (years, months, weeks, days) = calendar.date_until(date, other, largest);
    let mut internal = Internal { date: [years, months, weeks, days], time: 0 };
    if settings.smallest != Unit::Day || settings.increment != 1 {
        let origin = Origin { date, time: MIDNIGHT, calendar, zone: None };
        let dest = i128::from(other.epoch_days()) * NS_PER_DAY;
        internal = round_relative_duration(internal, dest, &origin, settings.largest, settings.increment, settings.smallest, settings.mode)?.0;
    }
    let mut result = Duration::from_internal(internal.date, internal.time, Unit::Day)?;
    if since {
        result = result.negated();
    }
    Ok(create(cx.heap(), super::DURATION, Record::Duration(result)))
}

async fn until(cx: Cx, args: Vec<Value>) -> R<Value> {
    difference(&cx, &args, false).await
}

async fn since(cx: Cx, args: Vec<Value>) -> R<Value> {
    difference(&cx, &args, true).await
}

async fn equals(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, calendar) = this_date(cx.heap(), &args)?;
    let (other, other_calendar) = to_temporal_date(&cx, arg(&args, 1), Value::Undefined).await?;
    Ok(Value::Bool(date == other && calendar == other_calendar))
}

async fn to_plain_date_time(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, calendar) = this_date(cx.heap(), &args)?;
    let time = match arg(&args, 1) {
        Value::Undefined => MIDNIGHT,
        item => to_temporal_time(&cx, item, Value::Undefined).await?,
    };
    if !datetime_within_limits(date, time) {
        return range("date-time is outside the supported range");
    }
    Ok(create(cx.heap(), PLAIN_DATE_TIME, Record::DateTime(date, time, calendar)))
}

async fn to_zoned_date_time(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, calendar) = this_date(cx.heap(), &args)?;
    let item = arg(&args, 1);
    let mut plain_time = Value::Undefined;
    let zone = if is_object(&item) {
        let zone = cx.get(&item, "timeZone").await;
        if matches!(zone, Value::Undefined) {
            to_time_zone_identifier(cx.heap(), &item)?
        } else {
            let zone = to_time_zone_identifier(cx.heap(), &zone)?;
            plain_time = cx.get(&item, "plainTime").await;
            zone
        }
    } else {
        to_time_zone_identifier(cx.heap(), &item)?
    };
    let ns = match plain_time {
        Value::Undefined => zoned::start_of_day(&zone, date)?,
        time => {
            let time = to_temporal_time(&cx, time, Value::Undefined).await?;
            zoned::epoch_ns_for(&zone, date, time, zoned::Disambiguation::Compatible)?
        }
    };
    create_zoned(cx.heap(), ns, zone, calendar)
}

pub fn date_string(date: Date, calendar: Calendar, show: ShowCalendar) -> String {
    let mut text = date_text(date);
    text.push_str(&calendar_annotation(calendar, show));
    text
}

async fn to_string(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, calendar) = this_date(cx.heap(), &args)?;
    let show = Opts::of(arg(&args, 1))?.show_calendar(&cx).await?;
    Ok(Value::String(JsStr::from(date_string(date, calendar, show))))
}

fn json_text(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (date, calendar) = this_date(heap, args)?;
    Ok(Value::String(JsStr::from(date_string(date, calendar, ShowCalendar::Auto))))
}

fn to_json(args: &[Value], heap: &mut Heap) -> R<Value> {
    json_text(args, heap)
}

fn value_of(_: &[Value], _: &mut Heap) -> R<Value> {
    type_error("Temporal objects cannot be compared with valueOf")
}

async fn to_locale_string(cx: Cx, args: Vec<Value>) -> R<Value> {
    locale::format(cx, args, PLAIN_DATE).await
}
