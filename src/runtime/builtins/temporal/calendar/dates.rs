//! Date arithmetic over `Model`: `NonISODateAdd` and `NonISODateUntil`.
use super::super::cx::{R, range};
use super::super::iso::{Date, DateUnit, MAX_EPOCH_DAYS, Overflow, from_epoch_days};
use super::model::{Model, Ymd};

const YEAR_SPAN: i64 = 300_000;

pub fn check_year(model: &dyn Model, year: i64) -> R<()> {
    if (year - model.year_guess(0)).abs() > YEAR_SPAN {
        return range("year is outside the supported range");
    }
    Ok(())
}

/// The ISO date of a calendar date; a year-month is checked by its own limits, so its first day may lie just outside.
pub fn to_iso(model: &dyn Model, year: i64, month: i64, day: i64, whole_date: bool) -> R<Date> {
    check_year(model, year)?;
    let days = model.to_days(year, month, day);
    if !whole_date {
        if days.abs() > 2 * MAX_EPOCH_DAYS {
            return range("date is outside the supported range");
        }
        return Ok(from_epoch_days(days));
    }
    if days.abs() > MAX_EPOCH_DAYS + 1 {
        return range("date is outside the supported range");
    }
    let date = Date::from_days(days)?;
    if !date.within_limits() {
        return range("date is outside the supported range");
    }
    Ok(date)
}

/// `BalanceNonISODate` for the month: any ordinal month into a year of the calendar.
pub fn balance_month(model: &dyn Model, mut year: i64, mut month: i64) -> R<(i64, i64)> {
    check_year(model, year)?;
    while month <= 0 {
        year -= 1;
        check_year(model, year)?;
        month += model.months_in_year(year);
    }
    loop {
        let months = model.months_in_year(year);
        if month <= months {
            return Ok((year, month));
        }
        month -= months;
        year += 1;
        check_year(model, year)?;
    }
}

fn balance_day(model: &dyn Model, year: i64, month: i64, day: i64) -> R<Ymd> {
    let days = model.to_days(year, month, 1).saturating_add(day - 1);
    if days.abs() > 4 * MAX_EPOCH_DAYS {
        return range("date is outside the supported range");
    }
    Ok(model.from_days(days))
}

/// `ConstrainMonthCode` in `year`; `None` when the month does not exist and `overflow` is reject.
pub fn constrain_code(model: &dyn Model, year: i64, code: (i64, bool), overflow: Overflow) -> Option<(i64, bool)> {
    if model.ordinal(year, code.0, code.1).is_some() {
        return Some(code);
    }
    if overflow == Overflow::Reject {
        return None;
    }
    Some((code.0 + i64::from(model.leap_forward()), false))
}

fn ordinal_of(model: &dyn Model, year: i64, code: (i64, bool)) -> i64 {
    model.ordinal(year, code.0, code.1).unwrap_or(1)
}

pub fn add(model: &dyn Model, date: Date, [years, months, weeks, days]: [i64; 4], overflow: Overflow) -> R<Date> {
    let parts = model.from_days(date.epoch_days());
    let year = parts.year.saturating_add(years);
    check_year(model, year)?;
    let code = model.month_code(parts.year, parts.month);
    let Some(code) = constrain_code(model, year, code, overflow) else { return range("month does not exist in that year") };
    let month = ordinal_of(model, year, code).saturating_add(months);
    let (year, month) = balance_month(model, year, month)?;
    let length = model.days_in_month(year, month);
    if parts.day > length && overflow == Overflow::Reject {
        return range("day does not exist in that month");
    }
    let start = model.to_days(year, month, parts.day.min(length));
    let total = i128::from(start) + i128::from(days) + 7 * i128::from(weeks);
    if total.abs() > i128::from(MAX_EPOCH_DAYS) + 1 {
        return range("date is outside the supported range");
    }
    let result = Date::from_days(total as i64)?;
    if !result.within_limits() {
        return range("date is outside the supported range");
    }
    Ok(result)
}

struct Compare<'a> {
    model: &'a dyn Model,
    sign: i64,
    from: Ymd,
    code: (i64, bool),
    to: Ymd,
    to_code: (i64, bool),
}

impl Compare<'_> {
    fn order<T: Ord>(&self, one: T, two: T) -> bool {
        self.sign * (one.cmp(&two) as i64) > 0
    }

    fn surpasses(&self, years: i64, months: i64, weeks: i64, days: i64) -> bool {
        let year = self.from.year.saturating_add(years);
        if year != self.to.year || self.code != self.to_code {
            if self.order((year, self.code), (self.to.year, self.to_code)) {
                return true;
            }
        } else if self.order(self.from.day, self.to.day) {
            return true;
        }
        let code = constrain_code(self.model, year, self.code, Overflow::Constrain).unwrap_or(self.code);
        let month = ordinal_of(self.model, year, code).saturating_add(months);
        let Ok((year, month)) = balance_month(self.model, year, month) else { return true };
        if self.order((year, month, self.from.day), (self.to.year, self.to.month, self.to.day)) {
            return true;
        }
        if weeks == 0 && days == 0 {
            return false;
        }
        let day = self.from.day.min(self.model.days_in_month(year, month));
        let Ok(balanced) = balance_day(self.model, year, month, day.saturating_add(7 * weeks).saturating_add(days)) else { return true };
        self.order((balanced.year, balanced.month, balanced.day), (self.to.year, self.to.month, self.to.day))
    }
}

/// The largest `n` in `0..` for which the monotone `surpasses` is still false, found below `bound`.
fn largest_before(sign: i64, bound: i64, surpasses: impl Fn(i64) -> bool) -> i64 {
    let (mut low, mut high) = (0, bound.max(1));
    while !surpasses(sign * high) {
        low = high;
        high *= 2;
    }
    while high - low > 1 {
        let middle = low + (high - low) / 2;
        if surpasses(sign * middle) {
            high = middle;
        } else {
            low = middle;
        }
    }
    sign * low
}

pub fn until(model: &dyn Model, one: Date, two: Date, largest: DateUnit) -> (i64, i64, i64, i64) {
    let (start, end) = (one.epoch_days(), two.epoch_days());
    let sign = match end.cmp(&start) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => return (0, 0, 0, 0),
        std::cmp::Ordering::Greater => 1,
    };
    let from = model.from_days(start);
    let to = model.from_days(end);
    let compare = Compare { model, sign, from, code: model.month_code(from.year, from.month), to, to_code: model.month_code(to.year, to.month) };
    let span = (end - start).abs();
    let years = if largest == DateUnit::Year { largest_before(sign, (to.year - from.year).abs() + 1, |n| compare.surpasses(n, 0, 0, 0)) } else { 0 };
    let months = if matches!(largest, DateUnit::Year | DateUnit::Month) { largest_before(sign, span / 29 + 2, |n| compare.surpasses(years, n, 0, 0)) } else { 0 };
    let weeks = if largest == DateUnit::Week { largest_before(sign, span / 7 + 2, |n| compare.surpasses(years, months, n, 0)) } else { 0 };
    let days = largest_before(sign, span + 2, |n| compare.surpasses(years, months, weeks, n));
    (years, months, weeks, days)
}
