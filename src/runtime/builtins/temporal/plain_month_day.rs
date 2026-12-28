//! `Temporal.PlainMonthDay`.
use super::calendar::{Calendar, Fields, Kind};
use super::coerce::{self, calendar_with_iso_default, prepare_calendar_fields};
use super::cx::{Cx, R, range, type_error};
use super::format::{calendar_annotation, date_text};
use super::locale;
use super::iso::{Date, Overflow};
use super::options::{Opts, ShowCalendar, narrow, to_integer_with_truncation};
use super::parse::{Goal, parse_iso_date_time};
use super::plain_date::{arg, create_date};
use super::{Def, PLAIN_MONTH_DAY, Record, create, def, initialize, this_record};
use crate::runtime::{Heap, JsStr, Value};

pub static DEFS: &[Def] = &[
    def!(ctor PLAIN_MONTH_DAY, 2, new construct),
    def!(static PLAIN_MONTH_DAY, "from", 1, task from),
    def!(get PLAIN_MONTH_DAY, "calendarId", sync calendar_id),
    def!(get PLAIN_MONTH_DAY, "monthCode", sync month_code),
    def!(get PLAIN_MONTH_DAY, "day", sync day),
    def!(method PLAIN_MONTH_DAY, "with", 1, task with),
    def!(method PLAIN_MONTH_DAY, "equals", 1, task equals),
    def!(method PLAIN_MONTH_DAY, "toString", 0, task to_string),
    def!(method PLAIN_MONTH_DAY, "toLocaleString", 0, task to_locale_string),
    def!(method PLAIN_MONTH_DAY, "toJSON", 0, sync to_json),
    def!(method PLAIN_MONTH_DAY, "valueOf", 0, sync value_of),
    def!(method PLAIN_MONTH_DAY, "toPlainDate", 1, task to_plain_date),
];

fn this_month_day(heap: &Heap, args: &[Value]) -> R<(Date, Calendar)> {
    match this_record(heap, args, PLAIN_MONTH_DAY)? {
        Record::MonthDay(date, calendar) => Ok((date, calendar)),
        _ => unreachable!(),
    }
}

pub fn create_month_day(heap: &mut Heap, date: Date, calendar: Calendar) -> R<Value> {
    if !date.within_limits() {
        return range("month-day is outside the supported range");
    }
    Ok(create(heap, PLAIN_MONTH_DAY, Record::MonthDay(date, calendar)))
}

async fn construct(cx: Cx, args: Vec<Value>) -> R<Value> {
    let month = to_integer_with_truncation(&cx, arg(&args, 1)).await?;
    let day = to_integer_with_truncation(&cx, arg(&args, 2)).await?;
    let calendar = match args.get(3) {
        None | Some(Value::Undefined) => Calendar::Iso8601,
        Some(Value::String(id)) => Calendar::parse(id.as_str())?,
        Some(_) => return type_error("calendar must be a string"),
    };
    let year = match arg(&args, 4) {
        Value::Undefined => 1972.0,
        value => to_integer_with_truncation(&cx, value).await?,
    };
    let [month, day, year] = [month, day, year].map(narrow);
    if !Date::is_valid(year, month, day) || year.abs() > 400_000 {
        return range("month-day is not valid");
    }
    let date = Date { year: year as i32, month: month as u8, day: day as u8 };
    if !date.within_limits() {
        return range("month-day is outside the supported range");
    }
    Ok(initialize(cx.heap(), &args[0], Record::MonthDay(date, calendar)))
}

async fn to_temporal_month_day(cx: &Cx, item: Value, options: Value) -> R<(Date, Calendar)> {
    if coerce::is_object(&item) {
        if let Some(Record::MonthDay(date, calendar)) = super::record(cx.heap(), &item) {
            Opts::of(options)?.overflow(cx).await?;
            return Ok((date, calendar));
        }
        let calendar = calendar_with_iso_default(cx, &item).await?;
        let fields = prepare_calendar_fields(cx, &item, calendar.field_names(Kind::MonthDay), &[], false).await?;
        let overflow = Opts::of(options)?.overflow(cx).await?;
        return Ok((calendar.month_day_from_fields(&fields, overflow)?, calendar));
    }
    let Value::String(text) = &item else { return type_error("month-day must be an object or a string") };
    let parsed = parse_iso_date_time(text.as_str(), Goal::MonthDay)?;
    let calendar = match &parsed.calendar {
        Some(id) => Calendar::parse(id)?,
        None => Calendar::Iso8601,
    };
    Opts::of(options)?.overflow(cx).await?;
    let (month, day) = (parsed.month.unwrap_or(1), parsed.day.unwrap_or(1));
    if calendar == Calendar::Iso8601 {
        return Ok((Date { year: 1972, month, day }, calendar));
    }
    let Some(year) = parsed.year else { return range("a month-day with a calendar needs a year") };
    let date = Date { year: year as i32, month, day };
    if !date.within_limits() {
        return range("month-day is outside the supported range");
    }
    Ok((calendar.month_day_from_fields(&month_day_fields(calendar, date), Overflow::Constrain)?, calendar))
}

async fn from(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, calendar) = to_temporal_month_day(&cx, arg(&args, 1), arg(&args, 2)).await?;
    create_month_day(cx.heap(), date, calendar)
}

fn calendar_id(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (_, calendar) = this_month_day(heap, args)?;
    Ok(Value::String(JsStr::from(calendar.id())))
}

fn month_code(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (date, calendar) = this_month_day(heap, args)?;
    Ok(Value::String(JsStr::from(calendar.month_code(date))))
}

fn day(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (date, calendar) = this_month_day(heap, args)?;
    Ok(Value::Int(calendar.day(date) as i32))
}

fn month_day_fields(calendar: Calendar, date: Date) -> Fields {
    Fields { month_code: Some(calendar.month_code(date)), day: Some(calendar.day(date)), ..Fields::default() }
}

async fn with(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, calendar) = this_month_day(cx.heap(), &args)?;
    let like = arg(&args, 1);
    if !coerce::is_partial_temporal_object(&cx, &like).await? {
        return type_error("argument must be an object with month-day fields");
    }
    let base = month_day_fields(calendar, date);
    let partial = prepare_calendar_fields(&cx, &like, calendar.field_names(Kind::MonthDay), &[], true).await?;
    let merged = calendar.merge_fields(&base, &partial);
    let overflow = Opts::of(arg(&args, 2))?.overflow(&cx).await?;
    let result = calendar.month_day_from_fields(&merged, overflow)?;
    create_month_day(cx.heap(), result, calendar)
}

async fn equals(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, calendar) = this_month_day(cx.heap(), &args)?;
    let (other, other_calendar) = to_temporal_month_day(&cx, arg(&args, 1), Value::Undefined).await?;
    Ok(Value::Bool(date == other && calendar == other_calendar))
}

fn month_day_string(date: Date, calendar: Calendar, show: ShowCalendar) -> String {
    let mut out = format!("{:02}-{:02}", date.month, date.day);
    if matches!(show, ShowCalendar::Always | ShowCalendar::Critical) || calendar != Calendar::Iso8601 {
        out = date_text(date);
    }
    out.push_str(&calendar_annotation(calendar, show));
    out
}

async fn to_string(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, calendar) = this_month_day(cx.heap(), &args)?;
    let show = Opts::of(arg(&args, 1))?.show_calendar(&cx).await?;
    Ok(Value::String(JsStr::from(month_day_string(date, calendar, show))))
}

fn json_text(args: &[Value], heap: &mut Heap) -> R<Value> {
    let (date, calendar) = this_month_day(heap, args)?;
    Ok(Value::String(JsStr::from(month_day_string(date, calendar, ShowCalendar::Auto))))
}

fn to_json(args: &[Value], heap: &mut Heap) -> R<Value> {
    json_text(args, heap)
}

fn value_of(_: &[Value], _: &mut Heap) -> R<Value> {
    type_error("Temporal objects cannot be compared with valueOf")
}

async fn to_plain_date(cx: Cx, args: Vec<Value>) -> R<Value> {
    let (date, calendar) = this_month_day(cx.heap(), &args)?;
    let item = arg(&args, 1);
    if !coerce::is_object(&item) {
        return type_error("argument must be an object");
    }
    let base = month_day_fields(calendar, date);
    let input = prepare_calendar_fields(&cx, &item, calendar.year_names(), &[], false).await?;
    let merged = calendar.merge_fields(&base, &input);
    let result = calendar.date_from_fields(&merged, Overflow::Constrain)?;
    create_date(cx.heap(), result, calendar)
}

async fn to_locale_string(cx: Cx, args: Vec<Value>) -> R<Value> {
    locale::format(cx, args, PLAIN_MONTH_DAY).await
}
