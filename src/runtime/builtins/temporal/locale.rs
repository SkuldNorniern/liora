//! What the self-hosted `Intl` reads from Temporal objects, and the hook `toLocaleString` calls.
use super::arith::Time;
use super::calendar::Calendar;
use super::cx::{Cx, R, type_error};
use super::iso::Date;
use super::zone::parse_identifier;
use super::{Record, record, this_record};
use crate::runtime::{Heap, JsStr, Value};

const MS_PER_DAY: i128 = 86_400_000;

fn text(value: String) -> Value {
    Value::String(JsStr::from(value))
}

fn date_ms(date: Date, time: Time) -> i128 {
    i128::from(date.epoch_days()) * MS_PER_DAY + time.as_ns().div_euclid(1_000_000)
}

/// `type;calendar;milliseconds;zone` for a Temporal object `Intl` can format, undefined for anything else.
/// Plain types count as UTC; a date without a time stands at noon.
pub fn info(args: &[Value], heap: &mut Heap) -> Value {
    let args = if args.len() > 1 { &args[1..] } else { args };
    let noon = super::arith::NOON;
    let (kind, calendar, ms, zone) = match args.first().and_then(|value| record(heap, value)) {
        Some(Record::Duration(duration)) => ("duration", "", duration.fields().iter().map(i128::to_string).collect::<Vec<_>>().join(","), String::new()),
        Some(Record::Instant(ns)) => ("instant", "", (ns.div_euclid(1_000_000)).to_string(), String::new()),
        Some(Record::Time(time)) => ("time", "", time.as_ns().div_euclid(1_000_000).to_string(), String::new()),
        Some(Record::Date(date, calendar)) => ("date", calendar.id(), date_ms(date, noon).to_string(), String::new()),
        Some(Record::DateTime(date, time, calendar)) => ("dateTime", calendar.id(), date_ms(date, time).to_string(), String::new()),
        Some(Record::YearMonth(date, calendar)) => ("yearMonth", calendar.id(), date_ms(date, noon).to_string(), String::new()),
        Some(Record::MonthDay(date, calendar)) => ("monthDay", calendar.id(), date_ms(date, noon).to_string(), String::new()),
        Some(Record::Zoned(ns, zone, calendar)) => ("zoned", calendar.id(), ns.div_euclid(1_000_000).to_string(), zone.id()),
        _ => return Value::Undefined,
    };
    text(format!("{kind};{calendar};{ms};{zone}"))
}

/// `era;eraYear;year;month;day` of the day a UTC time value falls on in a calendar, undefined for an unknown one.
pub fn fields(args: &[Value], _heap: &mut Heap) -> Value {
    let args = if args.len() > 2 { &args[1..] } else { args };
    let (Some(Value::String(name)), Some(ms)) = (args.first(), args.get(1).map(crate::runtime::builtins::to_number)) else { return Value::Undefined };
    let Ok(calendar) = Calendar::canonical(&name.to_string()) else { return Value::Undefined };
    let Ok(date) = Date::from_days((ms / MS_PER_DAY as f64).floor() as i64) else { return Value::Undefined };
    let era = calendar.era(date).unwrap_or("");
    let era_year = calendar.era_year(date).map(|year| year.to_string()).unwrap_or_default();
    text(format!("{era};{era_year};{};{};{}", calendar.year(date), calendar.month(date), calendar.day(date)))
}

/// The canonical spelling of a time zone name, undefined for a zone it does not know.
pub fn zone_id(args: &[Value], _heap: &mut Heap) -> Value {
    let args = if args.len() > 1 { &args[1..] } else { args };
    let Some(Value::String(name)) = args.first() else { return Value::Undefined };
    match parse_identifier(&name.to_string()) {
        Ok(zone) => text(zone.id()),
        Err(_) => Value::Undefined,
    }
}

/// A time zone's offset in milliseconds at a UTC time value, undefined for a zone it does not know.
pub fn offset(args: &[Value], _heap: &mut Heap) -> Value {
    let args = if args.len() > 2 { &args[1..] } else { args };
    let (Some(Value::String(name)), Some(ms)) = (args.first(), args.get(1).map(crate::runtime::builtins::to_number)) else { return Value::Undefined };
    let Ok(zone) = parse_identifier(&name.to_string()) else { return Value::Undefined };
    crate::runtime::builtins::number_to_value(zone.offset_ns_at(i128::from(ms as i64) * 1_000_000) as f64 / 1e6)
}

pub async fn format(cx: Cx, args: Vec<Value>, ty: usize) -> R<Value> {
    this_record(cx.heap(), &args, ty)?;
    let Some(hook) = cx.heap().realm.temporal.hook(cx.heap()) else { return type_error("Intl is not available") };
    let argument = |index: usize| args.get(index).cloned().unwrap_or(Value::Undefined);
    cx.call_r(hook, Value::Undefined, vec![args[0].clone(), argument(1), argument(2)]).await
}

