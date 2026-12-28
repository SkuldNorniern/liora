//! `Temporal.Instant`.
use super::arith::{Duration, Time, Unit};
use super::coerce::is_object;
use super::cx::{Cx, R, Throw, range, type_error};
use super::duration::{create_duration, to_temporal_duration};
use super::format::{date_text, offset_text, time_text};
use super::locale;
use super::iso::{self, NS_MAX_INSTANT, NS_MIN_INSTANT, NS_PER_DAY};
use super::options::{Group, Opts, difference_settings, seconds_precision, validate_increment, validate_unit};
use super::parse::{Goal, parse_iso_date_time};
use super::plain_date::arg;
use super::round::{self, Mode};
use super::zone::{TimeZone, to_time_zone_identifier};
use super::zoned_date_time::create_zoned;
use super::{Def, INSTANT, Record, create, def, initialize, this_record};
use crate::runtime::builtins::number_to_value;
use crate::runtime::{Heap, JsStr, Value};

pub static DEFS: &[Def] = &[
    def!(ctor INSTANT, 1, new construct),
    def!(static INSTANT, "from", 1, task from),
    def!(static INSTANT, "fromEpochMilliseconds", 1, task from_epoch_milliseconds),
    def!(static INSTANT, "fromEpochNanoseconds", 1, task from_epoch_nanoseconds),
    def!(static INSTANT, "compare", 2, task compare),
    def!(get INSTANT, "epochMilliseconds", sync epoch_milliseconds),
    def!(get INSTANT, "epochNanoseconds", sync epoch_nanoseconds),
    def!(method INSTANT, "add", 1, task add),
    def!(method INSTANT, "subtract", 1, task subtract),
    def!(method INSTANT, "until", 1, task until),
    def!(method INSTANT, "since", 1, task since),
    def!(method INSTANT, "round", 1, task round_instant),
    def!(method INSTANT, "equals", 1, task equals),
    def!(method INSTANT, "toString", 0, task to_string),
    def!(method INSTANT, "toLocaleString", 0, task to_locale_string),
    def!(method INSTANT, "toJSON", 0, sync to_json),
    def!(method INSTANT, "valueOf", 0, sync value_of),
    def!(method INSTANT, "toZonedDateTimeISO", 1, task to_zoned_date_time_iso),
];

fn this_instant(heap: &Heap, args: &[Value]) -> R<i128> {
    match this_record(heap, args, INSTANT)? {
        Record::Instant(ns) => Ok(ns),
        _ => unreachable!(),
    }
}

fn is_valid_epoch_ns(ns: i128) -> bool {
    (NS_MIN_INSTANT..=NS_MAX_INSTANT).contains(&ns)
}

pub fn create_instant(heap: &mut Heap, ns: i128) -> R<Value> {
    if !is_valid_epoch_ns(ns) {
        return range("epoch nanoseconds are outside the supported range");
    }
    Ok(create(heap, INSTANT, Record::Instant(ns)))
}

fn string_to_big_int(text: &str) -> R<i128> {
    let text = text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    let syntax = || Throw::Syntax("cannot convert string to a BigInt".into());
    if text.is_empty() {
        return Ok(0);
    }
    for (prefix, radix) in [("0x", 16), ("0X", 16), ("0o", 8), ("0O", 8), ("0b", 2), ("0B", 2)] {
        if let Some(digits) = text.strip_prefix(prefix) {
            return i128::from_str_radix(digits, radix).map_err(|_| syntax());
        }
    }
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(syntax());
    }
    match text.parse::<i128>() {
        Ok(value) => Ok(value),
        Err(_) => Ok(if text.starts_with('-') { i128::MIN } else { i128::MAX }),
    }
}

/// `ToBigInt`, as far as an epoch count needs it: out of the `i128` range saturates.
pub async fn to_big_int(cx: &Cx, value: Value) -> R<i128> {
    let primitive = cx.to_primitive(value, Some(false)).await?;
    match primitive {
        Value::BigInt(digits) => match digits.as_str().parse::<i128>() {
            Ok(value) => Ok(value),
            Err(_) => Ok(if digits.as_str().starts_with('-') { i128::MIN } else { i128::MAX }),
        },
        Value::Bool(flag) => Ok(i128::from(flag)),
        Value::String(text) => string_to_big_int(text.as_str()),
        Value::Symbol(_) => type_error("cannot convert a Symbol to a BigInt"),
        _ => type_error("cannot convert value to a BigInt"),
    }
}

async fn construct(cx: Cx, args: Vec<Value>) -> R<Value> {
    let ns = to_big_int(&cx, arg(&args, 1)).await?;
    if !is_valid_epoch_ns(ns) {
        return range("epoch nanoseconds are outside the supported range");
    }
    Ok(initialize(cx.heap(), &args[0], Record::Instant(ns)))
}

fn parse_instant(item: &Value) -> R<i128> {
    let Value::String(text) = item else { return type_error("instant must be a string") };
    let parsed = parse_iso_date_time(text.as_str(), Goal::Instant)?;
    let date = parsed.date();
    let time = parsed.time.unwrap_or(super::arith::MIDNIGHT);
    let offset = parsed.offset_ns.unwrap_or(0);
    let ns = i128::from(date.epoch_days()) * NS_PER_DAY + time.as_ns() - i128::from(offset);
    if !is_valid_epoch_ns(ns) {
        return range("instant is outside the supported range");
    }
    Ok(ns)
}

async fn instant_of(cx: &Cx, item: Value) -> R<i128> {
    if is_object(&item)
        && let Some(Record::Instant(ns) | Record::Zoned(ns, ..)) = super::record(cx.heap(), &item)
    {
        return Ok(ns);
    }
    let primitive = cx.to_primitive(item, Some(true)).await?;
    parse_instant(&primitive)
}

async fn from(cx: Cx, args: Vec<Value>) -> R<Value> {
    let ns = instant_of(&cx, arg(&args, 1)).await?;
    create_instant(cx.heap(), ns)
}

async fn from_epoch_milliseconds(cx: Cx, args: Vec<Value>) -> R<Value> {
    let ms = cx.to_number(arg(&args, 1)).await?;
    if !ms.is_finite() || ms.trunc() != ms {
        return range("epoch milliseconds must be an integer");
    }
    if ms.abs() > 8.64e15 {
        return range("epoch milliseconds are outside the supported range");
    }
    create_instant(cx.heap(), ms as i128 * 1_000_000)
}

async fn from_epoch_nanoseconds(cx: Cx, args: Vec<Value>) -> R<Value> {
    let ns = to_big_int(&cx, arg(&args, 1)).await?;
    create_instant(cx.heap(), ns)
}

async fn compare(cx: Cx, args: Vec<Value>) -> R<Value> {
    let one = instant_of(&cx, arg(&args, 1)).await?;
    let two = instant_of(&cx, arg(&args, 2)).await?;
    Ok(Value::Int(one.cmp(&two) as i32))
}

fn epoch_milliseconds(args: &[Value], heap: &mut Heap) -> R<Value> {
    let ns = this_instant(heap, args)?;
    Ok(number_to_value(ns.div_euclid(1_000_000) as f64))
}

fn epoch_nanoseconds(args: &[Value], heap: &mut Heap) -> R<Value> {
    let ns = this_instant(heap, args)?;
    Ok(Value::BigInt(JsStr::from(ns.to_string())))
}

async fn add_duration(cx: &Cx, args: &[Value], subtract: bool) -> R<Value> {
    let ns = this_instant(cx.heap(), args)?;
    let mut duration = to_temporal_duration(cx, arg(args, 1)).await?;
    if subtract {
        duration = duration.negated();
    }
    if duration.has_calendar_units() || duration.days != 0 {
        return range("years, months, weeks and days are not allowed");
    }
    create_instant(cx.heap(), ns + duration.time_ns())
}

async fn add(cx: Cx, args: Vec<Value>) -> R<Value> {
    add_duration(&cx, &args, false).await
}

async fn subtract(cx: Cx, args: Vec<Value>) -> R<Value> {
    add_duration(&cx, &args, true).await
}

async fn difference(cx: &Cx, args: &[Value], since: bool) -> R<Value> {
    let ns = this_instant(cx.heap(), args)?;
    let other = instant_of(cx, arg(args, 1)).await?;
    let options = Opts::of(arg(args, 2))?;
    let settings = difference_settings(cx, since, &options, Group::Time, &[], Unit::Nanosecond, Unit::Second).await?;
    let rounded = round::round_to_increment(other - ns, settings.smallest.ns() * settings.increment, settings.mode);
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

async fn round_instant(cx: Cx, args: Vec<Value>) -> R<Value> {
    let ns = this_instant(cx.heap(), &args)?;
    let options = Opts::of_unit_or_options(arg(&args, 1), "smallestUnit")?;
    let increment = options.rounding_increment(&cx).await?;
    let mode = options.rounding_mode(&cx, Mode::HalfExpand).await?;
    let smallest = validate_unit(options.unit(&cx, "smallestUnit").await?, Group::Time, false)?;
    let Some(Some(smallest)) = smallest else { return range("smallestUnit is required") };
    validate_increment(increment, NS_PER_DAY / smallest.ns(), true)?;
    let rounded = round::round_as_if_positive(ns, smallest.ns() * increment, mode);
    create_instant(cx.heap(), rounded)
}

async fn equals(cx: Cx, args: Vec<Value>) -> R<Value> {
    let ns = this_instant(cx.heap(), &args)?;
    let other = instant_of(&cx, arg(&args, 1)).await?;
    Ok(Value::Bool(ns == other))
}

fn instant_text(ns: i128, zone: Option<&TimeZone>, minutes_only: bool, digits: Option<u8>) -> String {
    let offset = zone.map_or(0, |zone| zone.offset_ns_at(ns));
    let local = ns + i128::from(offset);
    let (days, time) = (local.div_euclid(NS_PER_DAY), Time::from_ns(local.rem_euclid(NS_PER_DAY)));
    let date = iso::from_epoch_days(days as i64);
    let suffix = if zone.is_some() { offset_text(round::round_to_increment(i128::from(offset), 60_000_000_000, Mode::HalfExpand) as i64, true) } else { "Z".to_string() };
    format!("{}T{}{}", date_text(date), time_text(time, minutes_only, digits), suffix)
}

async fn to_string(cx: Cx, args: Vec<Value>) -> R<Value> {
    let ns = this_instant(cx.heap(), &args)?;
    let options = Opts::of(arg(&args, 1))?;
    let digits = options.fractional_digits(&cx).await?;
    let mode = options.rounding_mode(&cx, Mode::Trunc).await?;
    let smallest = options.unit(&cx, "smallestUnit").await?;
    let zone_value = options.get(&cx, "timeZone").await;
    let smallest = validate_unit(smallest, Group::Time, false)?.flatten();
    if smallest == Some(Unit::Hour) {
        return range("smallestUnit must be minute or smaller");
    }
    let zone = match zone_value {
        Value::Undefined => None,
        value => Some(to_time_zone_identifier(cx.heap(), &value)?),
    };
    let precision = seconds_precision(smallest, digits);
    let rounded = round::round_as_if_positive(ns, precision.unit.ns() * precision.increment, mode);
    if !is_valid_epoch_ns(rounded) {
        return range("epoch nanoseconds are outside the supported range");
    }
    Ok(Value::String(JsStr::from(instant_text(rounded, zone.as_ref(), precision.unit == Unit::Minute, precision.digits))))
}

fn json_text(args: &[Value], heap: &mut Heap) -> R<Value> {
    let ns = this_instant(heap, args)?;
    Ok(Value::String(JsStr::from(instant_text(ns, None, false, None))))
}

fn to_json(args: &[Value], heap: &mut Heap) -> R<Value> {
    json_text(args, heap)
}

fn value_of(_: &[Value], _: &mut Heap) -> R<Value> {
    type_error("Temporal objects cannot be compared with valueOf")
}

async fn to_zoned_date_time_iso(cx: Cx, args: Vec<Value>) -> R<Value> {
    let ns = this_instant(cx.heap(), &args)?;
    let zone = to_time_zone_identifier(cx.heap(), &arg(&args, 1))?;
    create_zoned(cx.heap(), ns, zone, super::calendar::Calendar::Iso8601)
}

async fn to_locale_string(cx: Cx, args: Vec<Value>) -> R<Value> {
    locale::format(cx, args, INSTANT).await
}
