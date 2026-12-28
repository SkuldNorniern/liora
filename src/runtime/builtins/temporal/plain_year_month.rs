//! `Temporal.PlainYearMonth`.
use super::arith::{Duration, MIDNIGHT, Unit};
use super::calendar::{Calendar, Fields, Kind};
use super::coerce::{self, calendar_with_iso_default, prepare_calendar_fields};
use super::cx::{Cx, R, range, type_error};
use super::duration::{create_duration, to_temporal_duration};
use super::format::{calendar_annotation, date_text, year_text};
use super::locale;
use super::iso::{self, Date, DateUnit, NS_PER_DAY, Overflow, year_month_within_limits};
use super::options::{Group, Opts, ShowCalendar, difference_settings, narrow, to_integer_with_truncation};
use super::parse::{Goal, parse_iso_date_time};
use super::plain_date::{arg, create_date};
use super::round::{Internal, Origin, round_relative_duration};
use super::{Def, PLAIN_YEAR_MONTH, Record, create, def, initialize, this_record};
use crate::runtime::builtins::number_to_value;
use crate::runtime::{Heap, JsStr, Value};

pub static DEFS: &[Def] = &[
    def!(ctor PLAIN_YEAR_MONTH, 2, new construct),
    def!(static PLAIN_YEAR_MONTH, "from", 1, task from),
    def!(static PLAIN_YEAR_MONTH, "compare", 2, task compare),
    def!(get PLAIN_YEAR_MONTH, "calendarId", sync calendar_id),
    def!(get PLAIN_YEAR_MONTH, "era", sync era),
    def!(get PLAIN_YEAR_MONTH, "eraYear", sync era_year),
    def!(get PLAIN_YEAR_MONTH, "year", sync year),
    def!(get PLAIN_YEAR_MONTH, "month", sync month),
    def!(get PLAIN_YEAR_MONTH, "monthCode", sync month_code),
    def!(get PLAIN_YEAR_MONTH, "daysInYear", sync days_in_year),
    def!(get PLAIN_YEAR_MONTH, "daysInMonth", sync days_in_month),
    def!(get PLAIN_YEAR_MONTH, "monthsInYear", sync months_in_year),
    def!(get PLAIN_YEAR_MONTH, "inLeapYear", sync in_leap_year),
    def!(method PLAIN_YEAR_MONTH, "with", 1, task with),
    def!(method PLAIN_YEAR_MONTH, "add", 1, task add),
    def!(method PLAIN_YEAR_MONTH, "subtract", 1, task subtract),
    def!(method PLAIN_YEAR_MONTH, "until", 1, task until),
    def!(method PLAIN_YEAR_MONTH, "since", 1, task since),
    def!(method PLAIN_YEAR_MONTH, "equals", 1, task equals),
    def!(method PLAIN_YEAR_MONTH, "toString", 0, task to_string),
    def!(method PLAIN_YEAR_MONTH, "toLocaleString", 0, task to_locale_string),
    def!(method PLAIN_YEAR_MONTH, "toJSON", 0, sync to_json),
    def!(method PLAIN_YEAR_MONTH, "valueOf", 0, sync value_of),
    def!(method PLAIN_YEAR_MONTH, "toPlainDate", 1, task to_plain_date),
];

fn this_year_month(heap: &Heap, args: &[Value]) -> R<(Date, Calendar)> {
    match this_record(heap, args, PLAIN_YEAR_MONTH)? {
        Record::YearMonth(date, calendar) => Ok((date, calendar)),
        _ => unreachable!(),
    }
}

pub fn create_year_month(heap: &mut Heap, date: Date, calendar: Calendar) -> R<Value> {
    if !year_month_within_limits(date.year.into(), date.month.into()) {
        return range("year-month is outside the supported range");
    }
    Ok(create(heap, PLAIN_YEAR_MONTH, Record::YearMonth(date, calendar)))
}

async fn construct(cx: Cx, args: Vec<Value>) -> R<Value> {
    let year = to_integer_with_truncation(&cx, arg(&args, 1)).await?;
    let month = to_integer_with_truncation(&cx, arg(&args, 2)).await?;
    let calendar = match args.get(3) {
        None | Some(Value::Undefined) => Calendar::Iso8601,
        Some(Value::String(id)) => Calendar::parse(id.as_str())?,
        Some(_) => return type_error("calendar must be a string"),
    };
    let day = match arg(&args, 4) {
        Value::Undefined => 1.0,
        value => to_integer_with_truncation(&cx, value).await?,
    };
    let [year, month, day] = [year, month, day].map(narrow);
    if !Date::is_valid(year, month, day) || year.abs() > 400_000 {
        return range("year-month is not valid");
    }
    let date = Date { year: year as i32, month: month as u8, day: day as u8 };
    if !year_month_within_limits(year, month) {
        return range("year-month is outside the supported range");
    }
    Ok(initialize(cx.heap(), &args[0], Record::YearMonth(date, calendar)))
}

/// `ToTemporalYearMonth`.
pub async fn to_temporal_year_month(cx: &Cx, item: Value, options: Value) -> R<(Date, Calendar)> {
    if coerce::is_object(&item) {
        if let Some(Record::YearMonth(date, calendar)) = super::record(cx.heap(), &item) {
            Opts::of(options)?.overflow(cx).await?;
            return Ok((date, calendar));
        }
        let calendar = calendar_with_iso_default(cx, &item).await?;
        let fields = prepare_calendar_fields(cx, &item, calendar.field_names(Kind::YearMonth), &[], false).await?;
        let overflow = Opts::of(options)?.overflow(cx).await?;
        return Ok((calendar.year_month_from_fields(&fields, overflow)?, calendar));
    }
    let Value::String(text) = &item else { return type_error("year-month must be an object or a string") };
    let parsed = parse_iso_date_time(text.as_str(), Goal::YearMonth)?;
    let calendar = match &parsed.calendar {
        Some(id) => Calendar::parse(id)?,
        None => Calendar::Iso8601,
    };
    Opts::of(options)?.overflow(cx).await?;
    if parsed.day.is_none() && calendar != Calendar::Iso8601 {
        return range("a year-month with a calendar needs a day");
    }
    let date = Date { year: parsed.year.unwrap_or(0) as i32, month: parsed.month.unwrap_or(1), day: parsed.day.unwrap_or(1) };
    if !year_month_within_limits(date.year.into(), date.month.into()) {
        return range("year-month is outside the supported range");
    }
    let fields = year_month_fields(calendar, date);
    Ok((calendar.year_month_from_fields(&fields, Overflow::Constrain)?, calendar))
}

async fn from(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, calendar) = to_temporal_year_month(&cx, arg(&args, 1), arg(&args, 2)).await?;
    create_year_month(cx.heap(), date, calendar)
}

async fn compare(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (one, _) = to_temporal_year_month(&cx, arg(&args, 1), Value::Undefined).await?;
    let (two, _) = to_temporal_year_month(&cx, arg(&args, 2), Value::Undefined).await?;
    Ok(Value::Int(one.cmp(&two) as i32))
}

fn calendar_id(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (_, calendar) = this_year_month(heap, args)?;
    Ok(Value::String(JsStr::from(calendar.id())))
}

macro_rules! getter {
    ($name:ident, |$date:ident, $calendar:ident| $body:expr) => {
        fn $name(args: &[Value], heap: &mut Heap) -> R<Value> {
            let ($date, $calendar) = this_year_month(heap, args)?;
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
getter!(days_in_year, |date, calendar| Value::Int(calendar.days_in_year(date) as i32));
getter!(days_in_month, |date, calendar| Value::Int(calendar.days_in_month(date) as i32));
getter!(months_in_year, |date, calendar| Value::Int(calendar.months_in_year(date) as i32));
getter!(in_leap_year, |date, calendar| Value::Bool(calendar.in_leap_year(date)));

fn first_day(calendar: Calendar, date: Date) -> R<Date> {
    let fields = Fields { day: Some(1), ..year_month_fields(calendar, date) };
    calendar.date_from_fields(&fields, Overflow::Constrain)
}

fn year_month_fields(calendar: Calendar, date: Date) -> Fields {
    Fields { year: Some(calendar.year(date)), month_code: Some(calendar.month_code(date)), ..Fields::default() }
}

async fn with(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, calendar) = this_year_month(cx.heap(), &args)?;
    let like = arg(&args, 1);
    if !coerce::is_partial_temporal_object(&cx, &like).await? {
        return type_error("argument must be an object with year-month fields");
    }
    let base = year_month_fields(calendar, date);
    let partial = prepare_calendar_fields(&cx, &like, calendar.field_names(Kind::YearMonth), &[], true).await?;
    let merged = calendar.merge_fields(&base, &partial);
    let overflow = Opts::of(arg(&args, 2))?.overflow(&cx).await?;
    let result = calendar.year_month_from_fields(&merged, overflow)?;
    create_year_month(cx.heap(), result, calendar)
}

async fn add_duration(cx: &Cx, args: &[Value], subtract: bool) -> R<Value> {
    let (date, calendar) = this_year_month(cx.heap(), args)?;
    let mut duration = to_temporal_duration(cx, arg(args, 1)).await?;
    if subtract {
        duration = duration.negated();
    }
    let overflow = Opts::of(arg(args, 2))?.overflow(cx).await?;
    if duration.weeks != 0 || duration.days != 0 || duration.time_ns() != 0 {
        return range("PlainYearMonth arithmetic takes no unit smaller than months");
    }
    let first = first_day(calendar, date)?;
    let added = calendar.date_add(first, [duration.years, duration.months, 0, 0], overflow)?;
    let result = calendar.year_month_from_fields(&year_month_fields(calendar, added), overflow)?;
    create_year_month(cx.heap(), result, calendar)
}

async fn add(cx: Cx, args: Vec<Value>) -> R<Value> {
    add_duration(&cx, &args, false).await
}

async fn subtract(cx: Cx, args: Vec<Value>) -> R<Value> {
    add_duration(&cx, &args, true).await
}

async fn difference(cx: &Cx, args: &[Value], since: bool) -> R<Value> {
    let (date, calendar) = this_year_month(cx.heap(), args)?;
    let (other, other_calendar) = to_temporal_year_month(cx, arg(args, 1), Value::Undefined).await?;
    if calendar != other_calendar {
        return range("calendars must match");
    }
    let options = Opts::of(arg(args, 2))?;
    let settings = difference_settings(cx, since, &options, Group::Date, &[Unit::Week, Unit::Day], Unit::Month, Unit::Year).await?;
    if date == other {
        return Ok(create_duration(cx.heap(), Duration::default()));
    }
    let (this_date, other_date) = (first_day(calendar, date)?, first_day(calendar, other)?);
    let largest = if settings.largest == Unit::Year { DateUnit::Year } else { DateUnit::Month };
    let (years, months, _, _) = calendar.date_until(this_date, other_date, largest);
    let mut internal = Internal { date: [years, months, 0, 0], time: 0 };
    if settings.smallest != Unit::Month || settings.increment != 1 {
        let origin = Origin { date: this_date, time: MIDNIGHT, calendar, zone: None };
        let dest = i128::from(other_date.epoch_days()) * NS_PER_DAY;
        internal = round_relative_duration(internal, dest, &origin, settings.largest, settings.increment, settings.smallest, settings.mode)?.0;
    }
    let mut result = Duration::from_internal(internal.date, internal.time, Unit::Day)?;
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

async fn equals(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, calendar) = this_year_month(cx.heap(), &args)?;
    let (other, other_calendar) = to_temporal_year_month(&cx, arg(&args, 1), Value::Undefined).await?;
    Ok(Value::Bool(date == other && calendar == other_calendar))
}

fn year_month_string(date: Date, calendar: Calendar, show: ShowCalendar) -> String {
    let mut out = String::new();
    year_text(&mut out, date.year.into());
    out.push_str(&format!("-{:02}", date.month));
    if matches!(show, ShowCalendar::Always | ShowCalendar::Critical) || calendar != Calendar::Iso8601 {
        out = date_text(date);
    }
    out.push_str(&calendar_annotation(calendar, show));
    out
}

async fn to_string(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, calendar) = this_year_month(cx.heap(), &args)?;
    let show = Opts::of(arg(&args, 1))?.show_calendar(&cx).await?;
    Ok(Value::String(JsStr::from(year_month_string(date, calendar, show))))
}

fn json_text(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (date, calendar) = this_year_month(heap, args)?;
    Ok(Value::String(JsStr::from(year_month_string(date, calendar, ShowCalendar::Auto))))
}

fn to_json(args: &[Value], heap: &mut Heap) -> R<Value> {
    json_text(args, heap)
}

fn value_of(_: &[Value], _: &mut Heap) -> R<Value> {
    type_error("Temporal objects cannot be compared with valueOf")
}

async fn to_plain_date(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, calendar) = this_year_month(cx.heap(), &args)?;
    let item = arg(&args, 1);
    if !coerce::is_object(&item) {
        return type_error("argument must be an object");
    }
    let base = year_month_fields(calendar, date);
    let input = prepare_calendar_fields(&cx, &item, &["day"], &["day"], false).await?;
    let merged = calendar.merge_fields(&base, &input);
    let result = calendar.date_from_fields(&merged, Overflow::Constrain)?;
    create_date(cx.heap(), result, calendar)
}

async fn to_locale_string(cx: Cx, args: Vec<Value>) -> R<Value> {
    locale::format(cx, args, PLAIN_YEAR_MONTH).await
}
