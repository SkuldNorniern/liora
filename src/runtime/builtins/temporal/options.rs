//! Reading options objects: each read is observable, in the order the specification makes them.
use super::arith::Unit;
use super::cx::{Cx, R, range, type_error};
use super::iso::Overflow;
use super::round::Mode;
use crate::runtime::{JsStr, Value};

/// What `GetOptionsObject` returned: nothing, the object, or the shorthand string of `round`.
#[derive(Clone)]
pub enum Opts {
    None,
    Object(Value),
    Smallest(String),
}

impl Opts {
    /// `GetOptionsObject`.
    pub fn of(value: Value) -> R<Opts> {
        match value {
            Value::Undefined => Ok(Opts::None),
            ref object if !object.is_primitive() => Ok(Opts::Object(value)),
            _ => type_error("options must be an object"),
        }
    }

    /// The first argument of `round`, `total`, ...: a string stands for `{ <key>: string }`.
    pub fn of_unit_or_options(value: Value, _key: &'static str) -> R<Opts> {
        match value {
            Value::Undefined => type_error("options are required"),
            Value::String(text) => Ok(Opts::Smallest(text.as_str().to_string())),
            other => Opts::of(other),
        }
    }

    pub async fn get(&self, cx: &Cx, name: &str) -> Value {
        match self {
            Opts::None => Value::Undefined,
            Opts::Object(object) => cx.get(object, name).await,
            Opts::Smallest(text) if name == "smallestUnit" || name == "unit" => Value::String(JsStr::from(text.as_str())),
            Opts::Smallest(_) => Value::Undefined,
        }
    }

    /// `GetOption` of string type, restricted to `allowed`.
    pub async fn string(&self, cx: &Cx, name: &str, allowed: &[&str]) -> R<Option<String>> {
        let value = self.get(cx, name).await;
        if matches!(value, Value::Undefined) {
            return Ok(None);
        }
        let text = cx.to_string(value).await?;
        if !allowed.contains(&text.as_str()) {
            return range("invalid option value");
        }
        Ok(Some(text))
    }

    pub async fn overflow(&self, cx: &Cx) -> R<Overflow> {
        Ok(match self.string(cx, "overflow", &["constrain", "reject"]).await?.as_deref() {
            Some("reject") => Overflow::Reject,
            _ => Overflow::Constrain,
        })
    }

    pub async fn rounding_mode(&self, cx: &Cx, default: Mode) -> R<Mode> {
        const MODES: [&str; 9] = ["ceil", "floor", "expand", "trunc", "halfCeil", "halfFloor", "halfExpand", "halfTrunc", "halfEven"];
        Ok(self.string(cx, "roundingMode", &MODES).await?.and_then(|text| Mode::parse(&text)).unwrap_or(default))
    }

    pub async fn rounding_increment(&self, cx: &Cx) -> R<i128> {
        let value = self.get(cx, "roundingIncrement").await;
        if matches!(value, Value::Undefined) {
            return Ok(1);
        }
        let increment = to_integer_with_truncation(cx, value).await?;
        if !(1.0..=1e9).contains(&increment) {
            return range("roundingIncrement is out of range");
        }
        Ok(increment as i128)
    }

    /// `GetTemporalUnitValuedOption`: `Some(None)` is `auto`.
    pub async fn unit(&self, cx: &Cx, name: &str) -> R<Option<Option<Unit>>> {
        let value = self.get(cx, name).await;
        if matches!(value, Value::Undefined) {
            return Ok(None);
        }
        let text = cx.to_string(value).await?;
        if text == "auto" {
            return Ok(Some(None));
        }
        match Unit::parse(&text) {
            Some(unit) => Ok(Some(Some(unit))),
            None => range("invalid unit"),
        }
    }

    /// `GetTemporalFractionalSecondDigitsOption`: `None` is `auto`.
    pub async fn fractional_digits(&self, cx: &Cx) -> R<Option<u8>> {
        let value = self.get(cx, "fractionalSecondDigits").await;
        match value {
            Value::Undefined => Ok(None),
            Value::Int(_) | Value::Number(_) => {
                let number = crate::runtime::builtins::to_number(&value);
                if !number.is_finite() {
                    return range("fractionalSecondDigits is out of range");
                }
                let digits = number.floor();
                if !(0.0..=9.0).contains(&digits) {
                    return range("fractionalSecondDigits is out of range");
                }
                Ok(Some(digits as u8))
            }
            other => {
                if cx.to_string(other).await? != "auto" {
                    return range("fractionalSecondDigits must be a number or auto");
                }
                Ok(None)
            }
        }
    }

    pub async fn show_calendar(&self, cx: &Cx) -> R<ShowCalendar> {
        Ok(match self.string(cx, "calendarName", &["auto", "always", "never", "critical"]).await?.as_deref() {
            Some("always") => ShowCalendar::Always,
            Some("never") => ShowCalendar::Never,
            Some("critical") => ShowCalendar::Critical,
            _ => ShowCalendar::Auto,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ShowCalendar {
    Auto,
    Always,
    Never,
    Critical,
}

/// Which units `ValidateTemporalUnitValue` accepts.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Date,
    Time,
    DateTime,
}

/// `ValidateTemporalUnitValue`: the unit, with `auto` mapped to `None`, or a RangeError.
pub fn validate_unit(value: Option<Option<Unit>>, group: Group, allow_auto: bool) -> R<Option<Option<Unit>>> {
    match value {
        None => Ok(None),
        Some(None) if allow_auto => Ok(Some(None)),
        Some(None) => range("auto is not allowed here"),
        Some(Some(unit)) => {
            if group == Group::Date && unit.is_time() || group == Group::Time && unit.is_date() {
                return range("unit is not allowed here");
            }
            Ok(Some(Some(unit)))
        }
    }
}

/// `ValidateTemporalRoundingIncrement`.
pub fn validate_increment(increment: i128, dividend: i128, inclusive: bool) -> R<()> {
    let maximum = if inclusive { dividend } else { dividend - 1 };
    if increment > maximum || dividend % increment != 0 {
        return range("roundingIncrement is out of range");
    }
    Ok(())
}

pub async fn to_integer_with_truncation(cx: &Cx, value: Value) -> R<f64> {
    let number = cx.to_number(value).await?;
    if !number.is_finite() {
        return range("value must be a finite number");
    }
    Ok(number.trunc() + 0.0)
}

pub async fn to_positive_integer_with_truncation(cx: &Cx, value: Value) -> R<f64> {
    let integer = to_integer_with_truncation(cx, value).await?;
    if integer <= 0.0 {
        return range("value must be positive");
    }
    Ok(integer)
}

pub async fn to_integer_if_integral(cx: &Cx, value: Value) -> R<f64> {
    let number = cx.to_number(value).await?;
    if !number.is_finite() || number.trunc() != number {
        return range("value must be an integer");
    }
    Ok(number + 0.0)
}

/// An integer in the range a date or time field can usefully have.
pub fn narrow(value: f64) -> i64 {
    value as i64
}

pub struct Settings {
    pub smallest: Unit,
    pub largest: Unit,
    pub mode: Mode,
    pub increment: i128,
}

/// `GetDifferenceSettings`.
pub async fn difference_settings(cx: &Cx, since: bool, options: &Opts, group: Group, disallowed: &[Unit], fallback_smallest: Unit, largest_default: Unit) -> R<Settings> {
    let largest = options.unit(cx, "largestUnit").await?;
    let increment = options.rounding_increment(cx).await?;
    let mut mode = options.rounding_mode(cx, Mode::Trunc).await?;
    let smallest = options.unit(cx, "smallestUnit").await?;
    let largest = validate_unit(largest, group, true)?;
    let smallest = validate_unit(smallest, group, false)?;
    let largest_unit = largest.flatten();
    if let Some(unit) = largest_unit
        && disallowed.contains(&unit)
    {
        return range("largestUnit is not allowed here");
    }
    let smallest = smallest.flatten().unwrap_or(fallback_smallest);
    if disallowed.contains(&smallest) {
        return range("smallestUnit is not allowed here");
    }
    let largest = largest_unit.unwrap_or_else(|| largest_default.larger(smallest));
    if largest.larger(smallest) != largest {
        return range("largestUnit must be larger than smallestUnit");
    }
    if let Some(maximum) = smallest.maximum_increment() {
        validate_increment(increment, maximum, false)?;
    }
    if since {
        mode = mode.negated();
    }
    Ok(Settings { smallest, largest, mode, increment })
}

pub struct Precision {
    pub digits: Option<u8>,
    pub unit: Unit,
    pub increment: i128,
}

/// `ToSecondsStringPrecisionRecord`: `digits` is `None` for as many as needed; `Unit::Minute` as the unit means minutes only.
pub fn seconds_precision(smallest: Option<Unit>, digits: Option<u8>) -> Precision {
    match smallest {
        Some(Unit::Minute) => Precision { digits: None, unit: Unit::Minute, increment: 1 },
        Some(Unit::Second) => Precision { digits: Some(0), unit: Unit::Second, increment: 1 },
        Some(Unit::Millisecond) => Precision { digits: Some(3), unit: Unit::Millisecond, increment: 1 },
        Some(Unit::Microsecond) => Precision { digits: Some(6), unit: Unit::Microsecond, increment: 1 },
        Some(_) => Precision { digits: Some(9), unit: Unit::Nanosecond, increment: 1 },
        None => match digits {
            None => Precision { digits: None, unit: Unit::Nanosecond, increment: 1 },
            Some(0) => Precision { digits: Some(0), unit: Unit::Second, increment: 1 },
            Some(count) if count <= 3 => Precision { digits: Some(count), unit: Unit::Millisecond, increment: 10i128.pow(3 - u32::from(count)) },
            Some(count) if count <= 6 => Precision { digits: Some(count), unit: Unit::Microsecond, increment: 10i128.pow(6 - u32::from(count)) },
            Some(count) => Precision { digits: Some(count), unit: Unit::Nanosecond, increment: 10i128.pow(9 - u32::from(count)) },
        },
    }
}

/// The options `toString` of times reads: digits, rounding mode and smallest unit.
pub async fn string_precision(cx: &Cx, options: &Opts) -> R<(Precision, Mode)> {
    let digits = options.fractional_digits(cx).await?;
    let mode = options.rounding_mode(cx, Mode::Trunc).await?;
    let smallest = validate_unit(options.unit(cx, "smallestUnit").await?, Group::Time, false)?.flatten();
    if smallest == Some(Unit::Hour) {
        return range("smallestUnit must be minute or smaller");
    }
    Ok((seconds_precision(smallest, digits), mode))
}
