use crate::runtime::JsStr;
use crate::runtime::{Heap, Value};
use std::time::{SystemTime, UNIX_EPOCH};

use super::native_call::{self, NativeStep};
use super::{BuiltinContext, BuiltinError, BuiltinFn};
use super::{number_to_value, to_number};

const MS_PER_DAY: f64 = 86_400_000.0;
const MS_PER_HOUR: f64 = 3_600_000.0;
const MS_PER_MINUTE: f64 = 60_000.0;
const MS_PER_SECOND: f64 = 1_000.0;

/// Names of every method installed on the Date prototype.
pub(crate) const PROTOTYPE_METHODS: &[&str] = &[
    "getTime",
    "valueOf",
    "toString",
    "toISOString",
    "getYear",
    "getFullYear",
    "setYear",
    "toGMTString",
    "toUTCString",
    "toDateString",
    "toTimeString",
    "toLocaleString",
    "toLocaleDateString",
    "toLocaleTimeString",
    "toJSON",
    "getDate",
    "getDay",
    "getHours",
    "getMinutes",
    "getSeconds",
    "getMilliseconds",
    "getMonth",
    "getTimezoneOffset",
    "getUTCFullYear",
    "getUTCMonth",
    "getUTCDate",
    "getUTCDay",
    "getUTCHours",
    "getUTCMinutes",
    "getUTCSeconds",
    "getUTCMilliseconds",
    "setTime",
    "setMilliseconds",
    "setSeconds",
    "setMinutes",
    "setHours",
    "setDate",
    "setMonth",
    "setFullYear",
    "setUTCMilliseconds",
    "setUTCSeconds",
    "setUTCMinutes",
    "setUTCHours",
    "setUTCDate",
    "setUTCMonth",
    "setUTCFullYear",
];

const MONTH_NAMES: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const WEEKDAY_NAMES: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

// Indexes into the broken-down time value used by getters and setters.
const YEAR: usize = 0;
const MONTH: usize = 1;
const DATE: usize = 2;
const HOURS: usize = 3;
const MINUTES: usize = 4;
const SECONDS: usize = 5;
const MILLIS: usize = 6;
const WEEKDAY: usize = 7;

fn receiver(args: &[Value], ctx: &mut BuiltinContext) -> Result<usize, BuiltinError> {
    args.first().and_then(Value::as_date_id).ok_or_else(|| {
        let message = Value::String(JsStr::from("this is not a Date object".to_string()));
        BuiltinError::Throw(super::error::type_error(&[message], ctx.heap))
    })
}

/// Runs a method of the Date prototype on a receiver that must be a date.
pub(super) fn call(method: BuiltinFn, args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    receiver(args, ctx)?;
    Ok(method(args, ctx.heap))
}

/// A setter: `plain` sets from numbers, `after` is `plain` for arguments that converted after
/// its receiver's time value was read, which is the last argument.
pub(super) struct Setter {
    plain: BuiltinFn,
    after: BuiltinFn,
    positions: &'static [usize],
}

pub(super) fn call_setter(setter: &Setter, args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let id = receiver(args, ctx)?;
    let unusual = |value: &Value| native_call::is_object(value) || matches!(value, Value::Symbol(_) | Value::BigInt(_));
    if !setter.positions.iter().any(|&position| args.get(position).is_some_and(unusual)) {
        return Ok((setter.plain)(args, ctx.heap));
    }
    let mut held = args.to_vec();
    held.push(Value::Number(ctx.heap.date_timestamp(id)));
    native_call::with_numbers_at(&held, setter.positions, false, setter.after, ctx.heap)
}

fn after(args: &[Value], heap: &mut Heap, plain: BuiltinFn, revives: bool) -> Value {
    let Some((Value::Number(time), rest)) = args.split_last() else { return Value::Undefined };
    if time.is_nan() && !revives {
        return Value::Number(f64::NAN);
    }
    if let Some(id) = rest.first().and_then(Value::as_date_id) {
        heap.set_date_timestamp(id, *time);
    }
    plain(rest, heap)
}

pub fn create(args: &[Value], heap: &mut Heap) -> Value {
    let ms = if args.len() >= 2 {
        // Components are local time; `make_day` rolls out-of-range fields over (e.g. day 0, month 12).
        let nums: Vec<f64> = args.iter().take(7).map(to_number).collect();
        let arg = |i: usize, default: f64| nums.get(i).copied().unwrap_or(default);
        let year = arg(0, f64::NAN);
        let year = if year.is_finite() && (0.0..=99.0).contains(&year.trunc()) {
            1900.0 + year.trunc()
        } else {
            year
        };
        let local = make_date(
            make_day(year, arg(1, 0.0), arg(2, 1.0)),
            make_time(arg(3, 0.0), arg(4, 0.0), arg(5, 0.0), arg(6, 0.0)),
        );
        time_clip(utc_from_local(local))
    } else {
        match args.first() {
            None => SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as f64)
                .unwrap_or(0.0),
            Some(Value::String(s)) => {
                let text = s.trim();
                time_clip(parse_iso(text).or_else(|| parse_legacy(text)).unwrap_or(f64::NAN))
            }
            Some(Value::Date(id)) => heap.date_timestamp(*id),
            Some(Value::Int(n)) => time_clip(*n as f64),
            Some(Value::Number(n)) => time_clip(*n),
            Some(v) => time_clip(to_number(v)),
        }
    };
    let id = heap.alloc_date(ms);
    Value::Date(id)
}

/// `new Date(value)` and `new Date(year, month, ...)`: objects convert first, which may run script.
pub fn create_converting(args: &[Value], ctx: &mut super::BuiltinContext) -> Result<Value, super::BuiltinError> {
    use super::native_call::{self, Hint};
    if !ctx.heap.constructing_builtin {
        let now = create(&[], ctx.heap);
        return Ok(to_string(&[now], ctx.heap));
    }
    match args {
        [Value::Date(_)] => Ok(create(args, ctx.heap)),
        [value] if native_call::needs_to_primitive(value, ctx.heap) => {
            let step = native_call::to_primitive(value.clone(), Hint::Default, ctx.heap, Box::new(|primitive, heap| match primitive {
                Value::Symbol(_) | Value::BigInt(_) => NativeStep::Throw(not_a_number(heap)),
                primitive => NativeStep::Done(create(&[primitive], heap)),
            }));
            native_call::run(step, ctx.heap)
        }
        [Value::Symbol(_) | Value::BigInt(_)] => Err(BuiltinError::Throw(not_a_number(ctx.heap))),
        [_, _, ..] => native_call::with_primitives_if_needed(args, Hint::Number, create, ctx.heap),
        _ => Ok(create(args, ctx.heap)),
    }
}

fn not_a_number(heap: &mut Heap) -> Value {
    let message = Value::String(JsStr::from("Cannot convert a Symbol or BigInt value to a number".to_string()));
    super::error::type_error(&[message], heap)
}

pub fn now(_args: &[Value], _heap: &mut Heap) -> Value {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0);
    number_to_value(ms)
}

pub fn get_time(args: &[Value], heap: &mut Heap) -> Value {
    let id = match args.first().and_then(Value::as_date_id) {
        Some(i) => i,
        None => return Value::Number(f64::NAN),
    };
    Value::Number(heap.date_timestamp(id))
}

/// The receiver's time value, or `None` when it is not a date or is NaN.
fn finite_time(args: &[Value], heap: &Heap) -> Option<f64> {
    let id = args.first().and_then(Value::as_date_id)?;
    let t = heap.date_timestamp(id);
    if t.is_finite() { Some(t) } else { None }
}

/// Offset of local time from UTC at time `t`, in milliseconds.
fn local_offset_ms(t: f64) -> f64 {
    crate::runtime::zone::local_offset_ms(t)
}

/// For the self-hosted `Intl`: the local zone's name.
pub fn zone_name(_args: &[Value], _heap: &mut Heap) -> Value {
    Value::String(JsStr::from(crate::runtime::zone::local_name()))
}

/// For the self-hosted `Intl`: `(name, time)` to the zone's offset in milliseconds, or undefined.
pub fn zone_offset(args: &[Value], _heap: &mut Heap) -> Value {
    let args = if let [Value::Object(_), rest @ ..] = args { rest } else { args };
    match (args.first(), args.get(1).map(super::to_number)) {
        (Some(Value::String(name)), Some(t)) => crate::runtime::zone::offset_ms(name, t).map(number_to_value).unwrap_or(Value::Undefined),
        _ => Value::Undefined,
    }
}

fn local_time(t: f64) -> f64 {
    t + local_offset_ms(t)
}

/// Converts a local time value to UTC (spec UTC(t)).
fn utc_from_local(t: f64) -> f64 {
    // The offset that holds at that local time, not at the same number read as UTC.
    t - local_offset_ms(t - local_offset_ms(t))
}

#[derive(Clone, Copy)]
struct Fields {
    year: i32,
    month: i32, // 0-based
    date: i32,
    hours: i32,
    minutes: i32,
    seconds: i32,
    millis: i32,
    weekday: i32,
}

fn fields(t: f64) -> Fields {
    let days = (t / MS_PER_DAY).floor();
    let time = t.rem_euclid(MS_PER_DAY) as i64;
    let (year, month, date) = days_to_ymd(days as i64);
    Fields {
        year,
        month: month - 1,
        date,
        hours: (time / 3_600_000) as i32,
        minutes: ((time / 60_000) % 60) as i32,
        seconds: ((time / 1_000) % 60) as i32,
        millis: (time % 1_000) as i32,
        weekday: (days as i64 + 4).rem_euclid(7) as i32,
    }
}

fn make_time(h: f64, m: f64, s: f64, ms: f64) -> f64 {
    if ![h, m, s, ms].iter().all(|v| v.is_finite()) {
        return f64::NAN;
    }
    h.trunc() * MS_PER_HOUR + m.trunc() * MS_PER_MINUTE + s.trunc() * MS_PER_SECOND + ms.trunc()
}

fn make_day(year: f64, month: f64, date: f64) -> f64 {
    if ![year, month, date].iter().all(|v| v.is_finite()) {
        return f64::NAN;
    }
    let ym = year.trunc() + (month.trunc() / 12.0).floor();
    if ym.abs() > 400_000.0 {
        return f64::NAN;
    }
    let mn = month.trunc().rem_euclid(12.0);
    let first_of_month = ymd_to_days(ym as i32, mn as i32 + 1, 1) as f64;
    first_of_month + date.trunc() - 1.0
}

fn make_date(day: f64, time: f64) -> f64 {
    if !day.is_finite() || !time.is_finite() {
        return f64::NAN;
    }
    day * MS_PER_DAY + time
}

fn get_part(args: &[Value], heap: &Heap, index: usize, utc: bool) -> Value {
    let t = match finite_time(args, heap) {
        Some(t) => t,
        None => return Value::Number(f64::NAN),
    };
    let f = fields(if utc { t } else { local_time(t) });
    let v = match index {
        YEAR => f.year,
        MONTH => f.month,
        DATE => f.date,
        HOURS => f.hours,
        MINUTES => f.minutes,
        SECONDS => f.seconds,
        MILLIS => f.millis,
        _ => f.weekday,
    };
    Value::Number(v as f64)
}

macro_rules! date_getters {
    ($($name:ident => $index:ident, $utc:expr;)*) => {
        $(
            pub fn $name(args: &[Value], heap: &mut Heap) -> Value {
                get_part(args, heap, $index, $utc)
            }
        )*
    };
}

date_getters! {
    get_date => DATE, false;
    get_day => WEEKDAY, false;
    get_hours => HOURS, false;
    get_minutes => MINUTES, false;
    get_seconds => SECONDS, false;
    get_milliseconds => MILLIS, false;
    get_month => MONTH, false;
    get_full_year => YEAR, false;
    get_utc_full_year => YEAR, true;
    get_utc_month => MONTH, true;
    get_utc_date => DATE, true;
    get_utc_day => WEEKDAY, true;
    get_utc_hours => HOURS, true;
    get_utc_minutes => MINUTES, true;
    get_utc_seconds => SECONDS, true;
    get_utc_milliseconds => MILLIS, true;
}

pub fn get_timezone_offset(args: &[Value], heap: &mut Heap) -> Value {
    match finite_time(args, heap) {
        // `0.0 - x` keeps a zero offset positive.
        Some(t) => Value::Number(0.0 - local_offset_ms(t) / MS_PER_MINUTE),
        None => Value::Number(f64::NAN),
    }
}

pub fn set_time(args: &[Value], heap: &mut Heap) -> Value {
    let id = match args.first().and_then(Value::as_date_id) {
        Some(i) => i,
        None => return Value::Number(f64::NAN),
    };
    let v = time_clip(args.get(1).map_or(f64::NAN, to_number));
    heap.set_date_timestamp(id, v);
    Value::Number(v)
}

/// Shared body of the setters. `first` is the index of the first component
/// being replaced and `max` how many arguments the setter reads.
fn set_parts(args: &[Value], heap: &mut Heap, first: usize, max: usize, utc: bool) -> Value {
    let id = match args.first().and_then(Value::as_date_id) {
        Some(i) => i,
        None => return Value::Number(f64::NAN),
    };
    let given = args.len().saturating_sub(1).clamp(1, max);
    let values: Vec<f64> = (0..given)
        .map(|i| args.get(i + 1).map_or(f64::NAN, to_number))
        .collect();

    let stored = heap.date_timestamp(id);
    let base = if !stored.is_nan() {
        stored
    } else if first == YEAR {
        // setFullYear revives an invalid date, starting from +0.
        0.0
    } else {
        return Value::Number(f64::NAN);
    };

    let f = fields(if utc { base } else { local_time(base) });
    let mut parts = [
        f.year as f64,
        f.month as f64,
        f.date as f64,
        f.hours as f64,
        f.minutes as f64,
        f.seconds as f64,
        f.millis as f64,
    ];
    for (i, v) in values.iter().enumerate() {
        parts[first + i] = *v;
    }

    let date = make_date(
        make_day(parts[0], parts[1], parts[2]),
        make_time(parts[3], parts[4], parts[5], parts[6]),
    );
    let u = time_clip(if utc { date } else { utc_from_local(date) });
    heap.set_date_timestamp(id, u);
    Value::Number(u)
}

macro_rules! date_setters {
    ($($name:ident, $after:ident, $konst:ident => $first:ident, $max:expr, $utc:expr, $positions:expr;)*) => {
        $(
            pub fn $name(args: &[Value], heap: &mut Heap) -> Value {
                set_parts(args, heap, $first, $max, $utc)
            }

            fn $after(args: &[Value], heap: &mut Heap) -> Value {
                after(args, heap, $name, $first == YEAR)
            }

            pub(super) const $konst: Setter = Setter { plain: $name, after: $after, positions: $positions };
        )*
    };
}

date_setters! {
    set_milliseconds, set_milliseconds_after, SET_MILLISECONDS => MILLIS, 1, false, &[1];
    set_seconds, set_seconds_after, SET_SECONDS => SECONDS, 2, false, &[1, 2];
    set_minutes, set_minutes_after, SET_MINUTES => MINUTES, 3, false, &[1, 2, 3];
    set_hours, set_hours_after, SET_HOURS => HOURS, 4, false, &[1, 2, 3, 4];
    set_date, set_date_after, SET_DATE => DATE, 1, false, &[1];
    set_month, set_month_after, SET_MONTH => MONTH, 2, false, &[1, 2];
    set_full_year, set_full_year_after, SET_FULL_YEAR => YEAR, 3, false, &[1, 2, 3];
    set_utc_milliseconds, set_utc_milliseconds_after, SET_UTC_MILLISECONDS => MILLIS, 1, true, &[1];
    set_utc_seconds, set_utc_seconds_after, SET_UTC_SECONDS => SECONDS, 2, true, &[1, 2];
    set_utc_minutes, set_utc_minutes_after, SET_UTC_MINUTES => MINUTES, 3, true, &[1, 2, 3];
    set_utc_hours, set_utc_hours_after, SET_UTC_HOURS => HOURS, 4, true, &[1, 2, 3, 4];
    set_utc_date, set_utc_date_after, SET_UTC_DATE => DATE, 1, true, &[1];
    set_utc_month, set_utc_month_after, SET_UTC_MONTH => MONTH, 2, true, &[1, 2];
    set_utc_full_year, set_utc_full_year_after, SET_UTC_FULL_YEAR => YEAR, 3, true, &[1, 2, 3];
}

fn set_time_after(args: &[Value], heap: &mut Heap) -> Value {
    after(args, heap, set_time, true)
}

pub(super) const SET_TIME: Setter = Setter { plain: set_time, after: set_time_after, positions: &[1] };

fn set_year_after(args: &[Value], heap: &mut Heap) -> Value {
    after(args, heap, set_year, true)
}

pub(super) const SET_YEAR: Setter = Setter { plain: set_year, after: set_year_after, positions: &[1] };

/// `Date.UTC(year, month = 0, day = 1, h = 0, m = 0, s = 0, ms = 0)`.
pub fn utc(args: &[Value], _heap: &mut Heap) -> Value {
    let nums: Vec<f64> = args.iter().take(7).map(to_number).collect();
    let arg = |i: usize, default: f64| nums.get(i).copied().unwrap_or(default);
    let year = arg(0, f64::NAN);
    let year = if year.is_finite() && (0.0..=99.0).contains(&year.trunc()) {
        1900.0 + year.trunc()
    } else {
        year
    };
    let date = make_date(
        make_day(year, arg(1, 0.0), arg(2, 1.0)),
        make_time(arg(3, 0.0), arg(4, 0.0), arg(5, 0.0), arg(6, 0.0)),
    );
    Value::Number(time_clip(date))
}

/// `Date.parse(string)`: ISO 8601 date-time forms, plus the toString and
/// toUTCString formats. Returns NaN when the string is not understood.
pub fn parse(args: &[Value], _heap: &mut Heap) -> Value {
    let text = match args.first() {
        Some(Value::String(s)) => s.to_string(),
        Some(other) => other.to_string().into(),
        None => return Value::Number(f64::NAN),
    };
    let t = parse_iso(text.trim()).or_else(|| parse_legacy(text.trim()));
    Value::Number(t.map(time_clip).unwrap_or(f64::NAN))
}

fn digits(b: &[u8], pos: &mut usize, n: usize) -> Option<u32> {
    let slice = b.get(*pos..*pos + n)?;
    if !slice.iter().all(|d| d.is_ascii_digit()) {
        return None;
    }
    *pos += n;
    Some(slice.iter().fold(0, |acc, d| acc * 10 + (*d - b'0') as u32))
}

fn parse_iso(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    let mut pos = 0;
    let year = match *b.first()? {
        sign @ (b'+' | b'-') => {
            pos = 1;
            let y = digits(b, &mut pos, 6)?;
            if sign == b'-' {
                if y == 0 {
                    return None;
                }
                -(y as f64)
            } else {
                y as f64
            }
        }
        _ => digits(b, &mut pos, 4)? as f64,
    };

    let (mut month, mut day) = (1.0, 1.0);
    if b.get(pos) == Some(&b'-') {
        pos += 1;
        month = digits(b, &mut pos, 2)? as f64;
        if b.get(pos) == Some(&b'-') {
            pos += 1;
            day = digits(b, &mut pos, 2)? as f64;
        }
    }

    let (mut h, mut mi, mut sec, mut ms) = (0.0, 0.0, 0.0, 0.0);
    let mut offset: Option<f64> = None;
    let has_time = pos < b.len();
    if has_time {
        if b[pos] != b'T' {
            return None;
        }
        pos += 1;
        h = digits(b, &mut pos, 2)? as f64;
        if b.get(pos) != Some(&b':') {
            return None;
        }
        pos += 1;
        mi = digits(b, &mut pos, 2)? as f64;
        if b.get(pos) == Some(&b':') {
            pos += 1;
            sec = digits(b, &mut pos, 2)? as f64;
            if b.get(pos) == Some(&b'.') {
                pos += 1;
                let start = pos;
                while pos < b.len() && b[pos].is_ascii_digit() {
                    pos += 1;
                }
                let frac = &b[start..pos];
                if frac.is_empty() {
                    return None;
                }
                // Keep milliseconds only; extra digits are truncated.
                for i in 0..3 {
                    let d = frac.get(i).map_or(0, |d| (*d - b'0') as u32);
                    ms = ms * 10.0 + d as f64;
                }
            }
        }
        match b.get(pos).copied() {
            Some(b'Z') => {
                pos += 1;
                offset = Some(0.0);
            }
            Some(sign @ (b'+' | b'-')) => {
                pos += 1;
                let oh = digits(b, &mut pos, 2)? as f64;
                if b.get(pos) != Some(&b':') {
                    return None;
                }
                pos += 1;
                let om = digits(b, &mut pos, 2)? as f64;
                let sign = if sign == b'-' { -1.0 } else { 1.0 };
                offset = Some(sign * (oh * 60.0 + om) * MS_PER_MINUTE);
            }
            _ => {}
        }
    }
    if pos != b.len() {
        return None;
    }

    if !(1.0..=12.0).contains(&month) || !(1.0..=31.0).contains(&day) {
        return None;
    }
    if h > 24.0 || mi > 59.0 || sec > 59.0 || (h == 24.0 && mi + sec + ms > 0.0) {
        return None;
    }

    let date = make_date(make_day(year, month - 1.0, day), make_time(h, mi, sec, ms));
    Some(match offset {
        Some(off) => date - off,
        // Date-only forms are UTC; date-time forms without an offset are local.
        None if has_time => utc_from_local(date),
        None => date,
    })
}

/// Parses "+HHMM", "+HH:MM" or "+HH" (a sign first) into minutes east of UTC.
fn parse_offset(s: &str) -> Option<i64> {
    let sign = match *s.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let digits: String = s[1..].chars().filter(|c| *c != ':').collect();
    if !matches!(digits.len(), 2 | 4) || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let h: i64 = digits[..2].parse().ok()?;
    let m: i64 = if digits.len() == 4 { digits[2..].parse().ok()? } else { 0 };
    Some(sign * (h * 60 + m))
}

/// `+001997-3-8`: the signed six-digit year and the rest of the date.
fn expanded_year_prefix(token: &str) -> Option<(i64, &str)> {
    let bytes = token.as_bytes();
    let sign = match *bytes.first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let digits = token.get(1..7)?;
    if !digits.bytes().all(|c| c.is_ascii_digit()) || bytes.get(7) != Some(&b'-') {
        return None;
    }
    Some((sign * digits.parse::<i64>().ok()?, &token[8..]))
}

/// A year written with one or two digits stands for 1950 to 2049.
fn expand_year(value: i64, digits: usize) -> i64 {
    match value {
        0..=49 if digits <= 2 => 2000 + value,
        50..=99 if digits <= 2 => 1900 + value,
        _ => value,
    }
}

/// A clock `h:m`, `h:m:s` or `h:m:s.f`, with its zone offset when one is attached.
fn parse_clock(token: &str) -> Option<((i64, i64, i64, i64), Option<i64>)> {
    let sign_at = token.rfind(['+', '-']).filter(|at| *at > 0);
    let (clock, zone) = match sign_at {
        Some(at) => (&token[..at], Some(parse_offset(&token[at..])?)),
        None => (token, None),
    };
    let parts: Vec<&str> = clock.split(':').collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let whole = |text: &str| text.bytes().all(|c| c.is_ascii_digit()).then(|| text.parse::<i64>().ok()).flatten();
    let hours = whole(parts[0])?;
    let minutes = whole(parts[1])?;
    let (seconds, millis) = match parts.get(2) {
        Some(text) => match text.split_once('.') {
            Some((whole_part, fraction)) => {
                let fraction = fraction.get(..fraction.len().min(3))?;
                let scale = 10_i64.pow(3 - fraction.len() as u32);
                (whole(whole_part)?, whole(fraction)? * scale)
            }
            None => (whole(text)?, 0),
        },
        None => (0, 0),
    };
    Some(((hours, minutes, seconds, millis), zone))
}

/// Parses the toString ("Thu Jan 01 1970 00:00:00 GMT+0000 (...)") and
/// toUTCString ("Thu, 01 Jan 1970 00:00:00 GMT") formats, and the common
/// written forms: "1/2/99 3:45 PM", "may 1 2000", "1997-3-8 11:19:10-07".
fn parse_legacy(s: &str) -> Option<f64> {
    let s = s.split('(').next()?;
    let mut month: Option<i64> = None;
    let mut numbers: Vec<(i64, usize)> = Vec::new();
    let mut time: Option<(i64, i64, i64, i64)> = None;
    let mut has_zone = false;
    let mut zone_minutes: i64 = 0;
    let mut numeric: Option<(i64, i64, i64)> = None;
    let mut meridiem: Option<bool> = None;

    for tok in s
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|t| !t.is_empty())
    {
        let lower = tok.to_ascii_lowercase();
        if let Some(rest) = tok.strip_prefix("GMT").or_else(|| tok.strip_prefix("UTC")) {
            has_zone = true;
            if !rest.is_empty() {
                zone_minutes = parse_offset(rest)?;
            }
        } else if tok == "Z" {
            has_zone = true;
        } else if lower == "am" || lower == "pm" {
            meridiem = Some(lower == "pm");
        } else if let Some((year, rest)) = expanded_year_prefix(tok) {
            let (_, month, day) = numeric_date(&format!("2000-{rest}"))?;
            numeric = Some((year, month, day));
        } else if tok.contains(['-', '/']) && !tok.contains(':') && !tok.starts_with(['+', '-']) {
            numeric = Some(numeric_date(tok)?);
        } else if (tok.starts_with('+') || tok.starts_with('-')) && !tok.contains(':') || tok.starts_with(['+', '-']) && time.is_some() {
            if numeric.is_some() && time.is_none() {
                return None;
            }
            has_zone = true;
            zone_minutes = parse_offset(tok)?;
        } else if tok.contains(':') {
            let clock = match lower.strip_suffix("am").map(|rest| (rest, false)).or_else(|| lower.strip_suffix("pm").map(|rest| (rest, true))) {
                Some((rest, pm)) => {
                    meridiem = Some(pm);
                    &tok[..rest.len()]
                }
                None => tok,
            };
            let (clock, zone) = match clock.strip_suffix('Z') {
                Some(clock) => {
                    has_zone = true;
                    (parse_clock(clock)?.0, None)
                }
                None => parse_clock(clock)?,
            };
            if let Some(offset) = zone {
                has_zone = true;
                zone_minutes = offset;
            }
            time = Some(clock);
        } else if tok.bytes().all(|c| c.is_ascii_digit()) {
            numbers.push((tok.parse().ok()?, tok.len()));
        } else {
            let head = tok.get(..3)?;
            if let Some(idx) = MONTH_NAMES.iter().position(|m| m.eq_ignore_ascii_case(head)) {
                month = Some(idx as i64 + 1);
            } else if !WEEKDAY_NAMES.iter().any(|w| w.eq_ignore_ascii_case(head)) {
                return None;
            }
        }
    }

    let (month, day, year) = match (numeric, month) {
        (Some(_), Some(_)) => return None,
        (Some((year, month, day)), None) if numbers.is_empty() => (month, day, year),
        (None, Some(month)) => match numbers.as_slice() {
            [(first, first_digits), (second, _)] if *first > 31 || *first_digits > 2 => (month, *second, expand_year(*first, *first_digits)),
            [(first, _), (second, second_digits)] => (month, *first, expand_year(*second, *second_digits)),
            _ => return None,
        },
        _ => return None,
    };
    if !(1..=31).contains(&day) {
        return None;
    }
    let (mut h, mi, sec, ms) = time.unwrap_or((0, 0, 0, 0));
    if let Some(pm) = meridiem {
        if !(1..=12).contains(&h) {
            return None;
        }
        h = h % 12 + if pm { 12 } else { 0 };
    }
    let date = make_date(
        make_day(year as f64, (month - 1) as f64, day as f64),
        make_time(h as f64, mi as f64, sec as f64, ms as f64),
    );
    Some(if has_zone {
        date - zone_minutes as f64 * MS_PER_MINUTE
    } else {
        utc_from_local(date)
    })
}

/// `2020-1-1`, `2020/1/1`, `2020-1`, `1-1-2020` and `1/2/99`: year, month and day.
fn numeric_date(token: &str) -> Option<(i64, i64, i64)> {
    let parts: Vec<&str> = token.split(['-', '/']).collect();
    if parts.iter().any(|part| part.is_empty() || part.len() > 4 || !part.bytes().all(|c| c.is_ascii_digit())) {
        return None;
    }
    let numbers: Vec<i64> = parts.iter().map(|part| part.parse().ok()).collect::<Option<_>>()?;
    let (year, month, day) = match (parts.as_slice(), numbers.as_slice()) {
        ([first, ..], [y, m]) if first.len() == 4 => (*y, *m, 1),
        ([first, ..], [y, m, d]) if first.len() == 4 || *y > 31 => (expand_year(*y, first.len()), *m, *d),
        ([_, _, last], [m, d, y]) if *m <= 12 => (expand_year(*y, last.len()), *m, *d),
        _ => return None,
    };
    ((1..=12).contains(&month) && (1..=31).contains(&day)).then_some((year, month, day))
}

fn time_clip(time: f64) -> f64 {
    if !time.is_finite() || time.abs() > 8.64e15 {
        f64::NAN
    } else {
        time.trunc() + 0.0
    }
}

fn ymd_to_days(y: i32, mo: i32, d: i32) -> i64 {
    let adj = if mo <= 2 { 1 } else { 0 };
    let y_adj = (y as i64).saturating_sub(adj as i64);
    let m = (mo + 9) % 12;
    let era = y_adj.div_euclid(400);
    let yoe = y_adj.rem_euclid(400);
    let doy = (153 * (m as i64) + 2) / 5 + (d as i64) - 1;
    let doe = 365 * yoe + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn days_to_ymd(days: i64) -> (i32, i32, i32) {
    let z = days + 719468;
    let era = (if z >= 0 { z } else { z - 146096 }) / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = (yoe + era * 400) as i32;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as i32;
    let mo = (mp + (if mp < 10 { 3 } else { -9 })) as i32;
    let y = y + (if mo <= 2 { 1 } else { 0 });
    (y, mo, d)
}

fn weekday_name(n: i64) -> &'static str {
    WEEKDAY_NAMES[n.rem_euclid(7) as usize]
}

fn month_name(mo: i32) -> &'static str {
    MONTH_NAMES.get((mo - 1) as usize).copied().unwrap_or("Jan")
}

fn year_string(y: i32) -> String {
    if y < 0 {
        format!("-{:04}", -y)
    } else {
        format!("{:04}", y)
    }
}

fn iso_year_string(y: i32) -> String {
    if (0..=9999).contains(&y) {
        format!("{:04}", y)
    } else if y < 0 {
        format!("-{:06}", -y)
    } else {
        format!("+{:06}", y)
    }
}

fn clock_string(f: &Fields) -> String {
    format!("{:02}:{:02}:{:02}", f.hours, f.minutes, f.seconds)
}

/// "GMT+0000" style offset label.
fn gmt_offset_string(offset_ms: f64) -> String {
    let minutes = (offset_ms / MS_PER_MINUTE) as i64;
    let sign = if minutes < 0 { '-' } else { '+' };
    let minutes = minutes.abs();
    format!("GMT{}{:02}{:02}", sign, minutes / 60, minutes % 60)
}

fn zone_string(t: f64) -> String {
    let zone = match crate::runtime::zone::local_name() {
        name if name == "UTC" => "Coordinated Universal Time".to_string(),
        name => name,
    };
    format!("{} ({zone})", gmt_offset_string(local_offset_ms(t)))
}

/// "Thu Jan 01 1970" for the local date at time `t`.
fn date_string(t: f64) -> String {
    let f = fields(local_time(t));
    format!(
        "{} {} {:02} {}",
        weekday_name(f.weekday as i64),
        month_name(f.month + 1),
        f.date,
        year_string(f.year)
    )
}

fn invalid_date() -> Value {
    Value::String(JsStr::from("Invalid Date".to_string()))
}

pub fn to_string(args: &[Value], heap: &mut Heap) -> Value {
    let t = match finite_time(args, heap) {
        Some(t) => t,
        None => return invalid_date(),
    };
    let f = fields(local_time(t));
    Value::String(JsStr::from(format!(
        "{} {} {}",
        date_string(t),
        clock_string(&f),
        zone_string(t)
    )))
}

pub fn to_date_string(args: &[Value], heap: &mut Heap) -> Value {
    match finite_time(args, heap) {
        Some(t) => Value::String(JsStr::from(date_string(t))),
        None => invalid_date(),
    }
}

pub fn to_time_string(args: &[Value], heap: &mut Heap) -> Value {
    match finite_time(args, heap) {
        Some(t) => {
            let f = fields(local_time(t));
            Value::String(JsStr::from(format!("{} {}", clock_string(&f), zone_string(t))))
        }
        None => invalid_date(),
    }
}

pub fn to_utc_string(args: &[Value], heap: &mut Heap) -> Value {
    let t = match finite_time(args, heap) {
        Some(t) => t,
        None => return invalid_date(),
    };
    let f = fields(t);
    Value::String(JsStr::from(format!(
        "{}, {:02} {} {} {} GMT",
        weekday_name(f.weekday as i64),
        f.date,
        month_name(f.month + 1),
        year_string(f.year),
        clock_string(&f)
    )))
}

pub fn to_gmt_string(args: &[Value], heap: &mut Heap) -> Value {
    to_utc_string(args, heap)
}

pub fn to_iso_string(args: &[Value], heap: &mut Heap) -> Value {
    let t = match finite_time(args, heap) {
        Some(t) => t,
        None => return invalid_date(),
    };
    let f = fields(t);
    Value::String(JsStr::from(format!(
        "{}-{:02}-{:02}T{}.{:03}Z",
        iso_year_string(f.year),
        f.month + 1,
        f.date,
        clock_string(&f),
        f.millis
    )))
}

pub fn to_iso_string_checked(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    receiver(args, ctx)?;
    if finite_time(args, ctx.heap).is_none() {
        let message = Value::String(JsStr::from("Invalid time value".to_string()));
        return Err(BuiltinError::Throw(super::error::range_error(&[message], ctx.heap)));
    }
    Ok(to_iso_string(args, ctx.heap))
}

/// `Date.prototype.toJSON`: works on any object, through `toISOString`.
pub fn to_json(args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    let this = args.first().cloned().unwrap_or(Value::Undefined);
    if matches!(this, Value::Undefined | Value::Null) {
        let message = Value::String(JsStr::from("Cannot convert undefined or null to object".to_string()));
        return Err(BuiltinError::Throw(super::error::type_error(&[message], ctx.heap)));
    }
    let object = super::object::to_object(&[this], ctx.heap);
    let step = native_call::to_primitive_with(object.clone(), native_call::Hint::Number, ctx.heap, vec![object], json_after_primitive);
    native_call::run(step, ctx.heap)
}

fn json_after_primitive(state: Vec<Value>, primitive: Value, heap: &mut Heap) -> NativeStep {
    if matches!(primitive, Value::Number(number) if !number.is_finite()) {
        return NativeStep::Done(Value::Null);
    }
    let object = state[0].clone();
    native_call::get_with(object.clone(), "toISOString", heap, vec![object], json_call_iso, |_, thrown, _| NativeStep::Throw(thrown))
}

fn json_call_iso(state: Vec<Value>, method: Value, heap: &mut Heap) -> NativeStep {
    if !super::is_callable_value(&method, heap) {
        let message = Value::String(JsStr::from("toISOString is not a function".to_string()));
        return NativeStep::Throw(super::error::type_error(&[message], heap));
    }
    NativeStep::call_with(method, state[0].clone(), Vec::new(), Vec::new(), |_, result, _| NativeStep::Done(result))
}

fn locale_date(f: &Fields) -> String {
    format!("{}/{}/{}", f.month + 1, f.date, f.year)
}

fn locale_time(f: &Fields) -> String {
    let h12 = if f.hours % 12 == 0 { 12 } else { f.hours % 12 };
    let period = if f.hours < 12 { "AM" } else { "PM" };
    format!("{}:{:02}:{:02} {}", h12, f.minutes, f.seconds, period)
}

pub fn to_locale_string(args: &[Value], heap: &mut Heap) -> Value {
    match finite_time(args, heap) {
        Some(t) => {
            let f = fields(local_time(t));
            Value::String(JsStr::from(format!("{}, {}", locale_date(&f), locale_time(&f))))
        }
        None => invalid_date(),
    }
}

pub fn to_locale_date_string(args: &[Value], heap: &mut Heap) -> Value {
    match finite_time(args, heap) {
        Some(t) => Value::String(JsStr::from(locale_date(&fields(local_time(t))))),
        None => invalid_date(),
    }
}

pub fn to_locale_time_string(args: &[Value], heap: &mut Heap) -> Value {
    match finite_time(args, heap) {
        Some(t) => Value::String(JsStr::from(locale_time(&fields(local_time(t))))),
        None => invalid_date(),
    }
}

pub fn get_year(args: &[Value], heap: &mut Heap) -> Value {
    match get_part(args, heap, YEAR, false) {
        Value::Number(year) => Value::Number(year - 1900.0),
        other => other,
    }
}


pub fn set_year(args: &[Value], heap: &mut Heap) -> Value {
    let id = match args.first().and_then(Value::as_date_id) {
        Some(i) => i,
        None => return Value::Number(f64::NAN),
    };

    let date_value = heap.date_timestamp(id);
    let year_number = args.get(1).map(super::to_number).unwrap_or(f64::NAN);

    if year_number.is_nan() {
        heap.set_date_timestamp(id, f64::NAN);
        return Value::Number(f64::NAN);
    }
    if !year_number.is_finite() {
        heap.set_date_timestamp(id, f64::NAN);
        return Value::Number(f64::NAN);
    }

    let local_time = if date_value.is_nan() { 0.0 } else { date_value };
    let time_within_day = local_time.rem_euclid(86_400_000.0);
    let day_number = ((local_time - time_within_day) / 86_400_000.0) as i64;
    let (_, month, day) = days_to_ymd(day_number);

    let mut full_year = year_number.trunc() as i64;
    if (0..=99).contains(&full_year) {
        full_year += 1900;
    }
    if full_year < i32::MIN as i64 || full_year > i32::MAX as i64 {
        heap.set_date_timestamp(id, f64::NAN);
        return Value::Number(f64::NAN);
    }

    let new_day_number = ymd_to_days(full_year as i32, month, day);
    let new_time = new_day_number as f64 * 86_400_000.0 + time_within_day;
    let clipped = time_clip(new_time);
    heap.set_date_timestamp(id, clipped);
    Value::Number(clipped)
}

#[cfg(test)]
mod tests {
    use super::parse_legacy;

    #[test]
    fn numeric_dates_without_zero_padding_parse() {
        assert_eq!(parse_legacy("2020-1-1 10:00:00Z"), Some(1577872800000.0));
        assert_eq!(parse_legacy("2020/1/1 10:00Z"), Some(1577872800000.0));
        assert_eq!(parse_legacy("1-1-2020 10:00Z"), Some(1577872800000.0));
        assert_eq!(parse_legacy("2020-13-1"), None);
        assert_eq!(parse_legacy("2020-1-32"), None);
    }

    #[test]
    fn short_years_meridiems_and_offsets_parse() {
        assert_eq!(parse_legacy("1/2/99 10:00Z"), parse_legacy("1/2/1999 10:00Z"));
        assert_eq!(parse_legacy("1/2/05 10:00Z"), parse_legacy("1/2/2005 10:00Z"));
        assert_eq!(parse_legacy("99/1/2 10:00Z"), parse_legacy("1/2/1999 10:00Z"));
        assert_eq!(parse_legacy("12/25/1999 3:45 PM Z"), parse_legacy("12/25/1999 15:45Z"));
        assert_eq!(parse_legacy("12/25/1999 12:05am Z"), parse_legacy("12/25/1999 00:05Z"));
        assert_eq!(parse_legacy("1997-3-8 11:19:10-07"), parse_legacy("1997-03-08 11:19:10-0700"));
        assert_eq!(parse_legacy("1997-3-8 1:1:1.01Z"), parse_legacy("1997-03-08 01:01:01.010Z"));
        assert_eq!(parse_legacy("1997-03-08 01:01:01.010Z").map(|t| t % 1000.0), Some(10.0));
        assert_eq!(parse_legacy("may 1 2000 Z"), parse_legacy("5/1/2000 Z"));
        assert_eq!(parse_legacy("1 2000 may Z"), parse_legacy("5/1/2000 Z"));
        assert_eq!(parse_legacy("13/13/13"), None);
        assert_eq!(parse_legacy("may 0 0"), None);
        assert_eq!(parse_legacy("+001997-3-8 Z"), parse_legacy("1997-03-08 Z"));
    }
}

