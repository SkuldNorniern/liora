//! Calendar fields of non-ISO calendars: `NonISOResolveFields`, `NonISOCalendarDateToISO` and the month-day reference date.
use super::super::cx::{R, range, type_error};
use super::super::iso::{self, Date, Overflow};
use super::dates::{check_year, constrain_code, to_iso};
use super::model::Model;
use super::{Fields, Id, Kind, eras};

pub struct Resolved {
    year: Option<i64>,
    month: Option<i64>,
    code: Option<(i64, bool)>,
    day: Option<i64>,
}

fn parse_code(code: &str) -> R<(i64, bool)> {
    let bytes = code.as_bytes();
    let leap = bytes.len() == 4 && bytes[3] == b'L';
    if !(bytes.len() == 3 || leap) || bytes[0] != b'M' || !bytes[1].is_ascii_digit() || !bytes[2].is_ascii_digit() {
        return range("invalid monthCode");
    }
    let number = i64::from(bytes[1] - b'0') * 10 + i64::from(bytes[2] - b'0');
    if number == 0 && !leap {
        return range("invalid monthCode");
    }
    Ok((number, leap))
}

fn valid_code(id: Id, (number, leap): (i64, bool)) -> bool {
    match (leap, number) {
        (false, 1..=12) => true,
        (false, 13) => matches!(id, Id::Coptic | Id::Ethioaa | Id::Ethiopic),
        (true, 1..=12) => matches!(id, Id::Chinese | Id::Dangi) || id == Id::Hebrew && number == 5,
        _ => false,
    }
}

pub fn resolve(id: Id, model: &dyn Model, fields: &Fields, kind: Kind) -> R<Resolved> {
    let has_eras = eras::has_eras(id);
    let needs_year = kind != Kind::MonthDay || fields.month_code.is_none() || fields.month.is_some();
    let needs_day = kind != Kind::YearMonth;
    if needs_year && fields.year.is_none() && (!has_eras || fields.era.is_none() || fields.era_year.is_none()) {
        return type_error("year is required");
    }
    if has_eras && fields.era.is_some() != fields.era_year.is_some() {
        return type_error("era and eraYear go together");
    }
    if needs_day && fields.day.is_none() {
        return type_error("day is required");
    }
    if fields.month.is_none() && fields.month_code.is_none() {
        return type_error("month or monthCode is required");
    }
    let mut year = fields.year;
    if let (true, Some(era), Some(era_year)) = (has_eras, &fields.era, fields.era_year) {
        let Some(arithmetic) = eras::arithmetic_year(id, era, era_year) else { return range("unknown era") };
        if year.is_some_and(|year| year != arithmetic) {
            return range("year does not match era and eraYear");
        }
        year = Some(arithmetic);
    }
    let code = match &fields.month_code {
        Some(code) => {
            let code = parse_code(code)?;
            if !valid_code(id, code) {
                return range("monthCode is not valid for this calendar");
            }
            Some(code)
        }
        None => None,
    };
    let mut month = fields.month;
    if let (Some(code), Some(year)) = (code, year) {
        check_year(model, year)?;
        let constrained = constrain_code(model, year, code, Overflow::Constrain).unwrap_or(code);
        let ordinal = model.ordinal(year, constrained.0, constrained.1);
        if month.is_some_and(|month| Some(month) != ordinal) {
            return range("month and monthCode do not agree");
        }
        month = ordinal;
    }
    Ok(Resolved { year, month, code, day: fields.day })
}

/// `NonISOCalendarDateToISO`.
pub fn date_to_iso(model: &dyn Model, resolved: &Resolved, overflow: Overflow, whole_date: bool) -> R<Date> {
    let (Some(year), Some(day)) = (resolved.year, resolved.day) else { return type_error("date needs year and day") };
    check_year(model, year)?;
    if let Some(code) = resolved.code {
        if constrain_code(model, year, code, overflow).is_none() {
            return range("monthCode does not exist in that year");
        }
    }
    let Some(month) = resolved.month else { return type_error("month is required") };
    let months = model.months_in_year(year);
    let month = if month > months {
        if overflow == Overflow::Reject {
            return range("month is out of range");
        }
        months
    } else {
        month
    };
    if month < 1 {
        return range("month is out of range");
    }
    let length = model.days_in_month(year, month);
    if day > length && overflow == Overflow::Reject {
        return range("day is out of range");
    }
    to_iso(model, year, month, day.min(length), whole_date)
}

fn reference_date(model: &dyn Model, code: (i64, bool), day: i64) -> Option<i64> {
    let exists = |year: i64| {
        let month = model.ordinal(year, code.0, code.1)?;
        (day <= model.days_in_month(year, month)).then(|| model.to_days(year, month, day))
    };
    let (start, end, later) = (iso::epoch_days(1900, 1, 1), iso::epoch_days(1972, 12, 31), iso::epoch_days(2035, 12, 31));
    let (first, last) = (model.from_days(start).year, model.from_days(end).year);
    if let Some(days) = (first..=last).rev().filter_map(exists).find(|days| (start..=end).contains(days)) {
        return Some(days);
    }
    (last..=model.from_days(later).year).filter_map(exists).find(|days| (end + 1..=later).contains(days))
}

fn longest_month(id: Id, model: &dyn Model, code: (i64, bool)) -> i64 {
    if matches!(id, Id::Chinese | Id::Dangi) {
        return 30;
    }
    let start = model.year_guess(0);
    (start..start + 800).filter_map(|year| model.ordinal(year, code.0, code.1).map(|month| model.days_in_month(year, month))).max().unwrap_or(30)
}

/// `NonISOMonthDayToISOReferenceDate`.
pub fn month_day_to_iso(id: Id, model: &dyn Model, resolved: &Resolved, overflow: Overflow) -> R<Date> {
    let Some(day) = resolved.day else { return type_error("month-day needs day") };
    let (mut code, mut limit) = match (resolved.year, resolved.code) {
        (Some(year), code) => {
            check_year(model, year)?;
            let months = model.months_in_year(year);
            let month = resolved.month.unwrap_or(1);
            let month = if month > months {
                if overflow == Overflow::Reject {
                    return range("month is out of range");
                }
                months
            } else {
                month
            };
            let code = match code {
                Some(code) => match constrain_code(model, year, code, overflow) {
                    Some(code) => code,
                    None => return range("monthCode does not exist in that year"),
                },
                None => model.month_code(year, month),
            };
            (code, model.days_in_month(year, month))
        }
        (None, Some(code)) => (code, longest_month(id, model, code)),
        (None, None) => return type_error("month-day needs monthCode or year"),
    };
    if day > limit && overflow == Overflow::Reject {
        return range("day is out of range");
    }
    let mut day = day.min(limit);
    let days = loop {
        if let Some(days) = reference_date(model, code, day) {
            break days;
        }
        if !matches!(id, Id::Chinese | Id::Dangi) || day < 1 {
            return range("date is not valid");
        }
        if overflow == Overflow::Reject {
            return range("date does not occur");
        }
        if code.1 {
            code.1 = false;
        } else {
            limit = 29;
            day = day.min(limit);
        }
    };
    Date::from_days(days)
}
