//! `Temporal.PlainTime`.
use super::locale;
use super::arith::{Duration, Time, Unit};
use super::coerce::{self, read_time_record, time_from_fields, to_temporal_time};
use super::cx::{Cx, R, range, type_error};
use super::duration::{create_duration, to_temporal_duration};
use super::format::time_text;
use super::options::{Group, Opts, difference_settings, narrow, string_precision, to_integer_with_truncation, validate_increment, validate_unit};
use super::plain_date::arg;
use super::round::{self, Mode};
use super::{Def, PLAIN_TIME, Record, create, def, initialize, this_record};
use crate::runtime::{Heap, JsStr, Value};

pub static DEFS: &[Def] = &[
    def!(ctor PLAIN_TIME, 0, new construct),
    def!(static PLAIN_TIME, "from", 1, task from),
    def!(static PLAIN_TIME, "compare", 2, task compare),
    def!(get PLAIN_TIME, "hour", sync hour),
    def!(get PLAIN_TIME, "minute", sync minute),
    def!(get PLAIN_TIME, "second", sync second),
    def!(get PLAIN_TIME, "millisecond", sync millisecond),
    def!(get PLAIN_TIME, "microsecond", sync microsecond),
    def!(get PLAIN_TIME, "nanosecond", sync nanosecond),
    def!(method PLAIN_TIME, "add", 1, task add),
    def!(method PLAIN_TIME, "subtract", 1, task subtract),
    def!(method PLAIN_TIME, "with", 1, task with),
    def!(method PLAIN_TIME, "until", 1, task until),
    def!(method PLAIN_TIME, "since", 1, task since),
    def!(method PLAIN_TIME, "round", 1, task round_time),
    def!(method PLAIN_TIME, "equals", 1, task equals),
    def!(method PLAIN_TIME, "toString", 0, task to_string),
    def!(method PLAIN_TIME, "toLocaleString", 0, task to_locale_string),
    def!(method PLAIN_TIME, "toJSON", 0, sync to_json),
    def!(method PLAIN_TIME, "valueOf", 0, sync value_of),
];

fn this_time(heap: &Heap, args: &[Value]) -> R<Time> {
    match this_record(heap, args, PLAIN_TIME)? {
        Record::Time(time) => Ok(time),
        _ => unreachable!(),
    }
}

pub fn create_time(heap: &mut Heap, time: Time) -> Value {
    create(heap, PLAIN_TIME, Record::Time(time))
}

async fn construct(cx: Cx, args: Vec<Value>) -> R<Value> {
    let mut parts = [0i64; 6];
    for (index, part) in parts.iter_mut().enumerate() {
        let value = arg(&args, index + 1);
        if !matches!(value, Value::Undefined) {
            *part = narrow(to_integer_with_truncation(&cx, value).await?);
        }
    }
    let time = Time::regulate(parts, true)?;
    Ok(initialize(cx.heap(), &args[0], Record::Time(time)))
}

async fn from(cx: Cx, args: Vec<Value>) -> R<Value> {
    let time = to_temporal_time(&cx, arg(&args, 1), arg(&args, 2)).await?;
    Ok(create_time(cx.heap(), time))
}

async fn compare(cx: Cx, args: Vec<Value>) -> R<Value> {
    let one = to_temporal_time(&cx, arg(&args, 1), Value::Undefined).await?;
    let two = to_temporal_time(&cx, arg(&args, 2), Value::Undefined).await?;
    Ok(Value::Int(one.cmp(&two) as i32))
}

macro_rules! getter {
    ($name:ident, $field:ident) => {
        fn $name(args: &[Value], heap: &mut Heap) -> R<Value> {
            Ok(Value::Int(this_time(heap, args)?.$field.into()))
        }
    };
}

getter!(hour, hour);
getter!(minute, minute);
getter!(second, second);
getter!(millisecond, millisecond);
getter!(microsecond, microsecond);
getter!(nanosecond, nanosecond);

async fn add_duration(cx: &Cx, args: &[Value], subtract: bool) -> R<Value> {
    let time = this_time(cx.heap(), args)?;
    let mut duration: Duration = to_temporal_duration(cx, arg(args, 1)).await?;
    if subtract {
        duration = duration.negated();
    }
    let (_, result) = Time::balance(time.as_ns() + duration.time_ns_with_days() % super::iso::NS_PER_DAY);
    Ok(create_time(cx.heap(), result))
}

async fn add(cx: Cx, args: Vec<Value>) -> R<Value> {
    add_duration(&cx, &args, false).await
}

async fn subtract(cx: Cx, args: Vec<Value>) -> R<Value> {
    add_duration(&cx, &args, true).await
}

async fn with(cx: Cx, args: Vec<Value>) -> R<Value> {
    let time = this_time(cx.heap(), &args)?;
    let like = arg(&args, 1);
    if !coerce::is_partial_temporal_object(&cx, &like).await? {
        return type_error("argument must be an object with time fields");
    }
    let partial = read_time_record(&cx, &like, true).await?;
    let overflow = Opts::of(arg(&args, 2))?.overflow(&cx).await?;
    let current = [time.hour, time.minute, time.second].map(i64::from).into_iter().chain([time.millisecond, time.microsecond, time.nanosecond].map(i64::from));
    let mut fields = super::calendar::Fields::default();
    for (index, value) in current.enumerate() {
        fields.time[index] = Some(partial[index].unwrap_or(value));
    }
    let result = time_from_fields(&fields, overflow)?;
    Ok(create_time(cx.heap(), result))
}

async fn difference(cx: &Cx, args: &[Value], since: bool) -> R<Value> {
    let time = this_time(cx.heap(), args)?;
    let other = to_temporal_time(cx, arg(args, 1), Value::Undefined).await?;
    let options = Opts::of(arg(args, 2))?;
    let settings = difference_settings(cx, since, &options, Group::Time, &[], Unit::Nanosecond, Unit::Hour).await?;
    let difference = other.as_ns() - time.as_ns();
    let rounded = round::round_to_increment(difference, settings.smallest.ns() * settings.increment, settings.mode);
    let mut result = Duration::from_internal([0; 4], rounded, settings.largest)?;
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

async fn round_time(cx: Cx, args: Vec<Value>) -> R<Value> {
    let time = this_time(cx.heap(), &args)?;
    let options = Opts::of_unit_or_options(arg(&args, 1), "smallestUnit")?;
    let increment = options.rounding_increment(&cx).await?;
    let mode = options.rounding_mode(&cx, Mode::HalfExpand).await?;
    let smallest = validate_unit(options.unit(&cx, "smallestUnit").await?, Group::Time, false)?;
    let Some(Some(smallest)) = smallest else { return range("smallestUnit is required") };
    validate_increment(increment, smallest.maximum_increment().unwrap_or(24), false)?;
    let (_, rounded) = round::round_time(time, increment, smallest, mode);
    Ok(create_time(cx.heap(), rounded))
}

async fn equals(cx: Cx, args: Vec<Value>) -> R<Value> {
    let time = this_time(cx.heap(), &args)?;
    let other = to_temporal_time(&cx, arg(&args, 1), Value::Undefined).await?;
    Ok(Value::Bool(time == other))
}

async fn to_string(cx: Cx, args: Vec<Value>) -> R<Value> {
    let time = this_time(cx.heap(), &args)?;
    let options = Opts::of(arg(&args, 1))?;
    let (precision, mode) = string_precision(&cx, &options).await?;
    let (_, rounded) = round::round_time(time, precision.increment, precision.unit, mode);
    Ok(Value::String(JsStr::from(time_text(rounded, precision.unit == Unit::Minute, precision.digits))))
}

fn json_text(args: &[Value], heap: &mut Heap) -> R<Value> {
    let time = this_time(heap, args)?;
    Ok(Value::String(JsStr::from(time_text(time, false, None))))
}

fn to_json(args: &[Value], heap: &mut Heap) -> R<Value> {
    json_text(args, heap)
}

fn value_of(_: &[Value], _: &mut Heap) -> R<Value> {
    type_error("Temporal objects cannot be compared with valueOf")
}

async fn to_locale_string(cx: Cx, args: Vec<Value>) -> R<Value> {
    locale::format(cx, args, PLAIN_TIME).await
}
