//! The proleptic Gregorian calendar: dates as year, month and day, and days since 1970-01-01.
use super::cx::{R, range};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Date {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

pub const NS_PER_DAY: i128 = 86_400_000_000_000;
pub const MAX_EPOCH_DAYS: i64 = 100_000_000;
pub const NS_MAX_INSTANT: i128 = NS_PER_DAY * MAX_EPOCH_DAYS as i128;
pub const NS_MIN_INSTANT: i128 = -NS_MAX_INSTANT;

pub fn is_leap_year(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

pub fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => 28 + i64::from(is_leap_year(year)),
    }
}

pub fn days_in_year(year: i64) -> i64 {
    365 + i64::from(is_leap_year(year))
}

/// Days from 1970-01-01 to the date, month and day taken as they are (day 0 is the day before).
pub fn epoch_days(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted_month = (month + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

pub fn from_epoch_days(days: i64) -> Date {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    Date { year: year as i32, month: month as u8, day: day as u8 }
}

impl Date {
    pub fn epoch_days(self) -> i64 {
        epoch_days(self.year.into(), self.month.into(), self.day.into())
    }

    /// Monday is 1.
    pub fn day_of_week(self) -> i64 {
        (self.epoch_days() + 3).rem_euclid(7) + 1
    }

    pub fn day_of_year(self) -> i64 {
        self.epoch_days() - epoch_days(self.year.into(), 1, 1) + 1
    }

    pub fn week_of_year(self) -> (i64, i64) {
        let week = (self.day_of_year() - self.day_of_week() + 10) / 7;
        let year = i64::from(self.year);
        if week < 1 {
            let previous = year - 1;
            let weeks = weeks_in_year(previous);
            return (weeks, previous);
        }
        if week > weeks_in_year(year) {
            return (1, year + 1);
        }
        (week, year)
    }

    pub fn within_limits(self) -> bool {
        datetime_within_limits(self, super::arith::NOON)
    }

    pub fn is_valid(year: i64, month: i64, day: i64) -> bool {
        (1..=12).contains(&month) && day >= 1 && day <= days_in_month(year, month)
    }

    pub fn from_days(days: i64) -> R<Date> {
        if days.abs() > MAX_EPOCH_DAYS + 1 {
            return range("date is outside the supported range");
        }
        Ok(from_epoch_days(days))
    }
}

fn weeks_in_year(year: i64) -> i64 {
    let jan1 = (epoch_days(year, 1, 1) + 3).rem_euclid(7) + 1;
    if jan1 == 4 || (jan1 == 3 && is_leap_year(year)) { 53 } else { 52 }
}

pub fn datetime_within_limits(date: Date, time: super::arith::Time) -> bool {
    let days = date.epoch_days();
    if days.abs() > MAX_EPOCH_DAYS + 1 {
        return false;
    }
    let ns = i128::from(days) * NS_PER_DAY + time.as_ns();
    ns > NS_MIN_INSTANT - NS_PER_DAY && ns < NS_MAX_INSTANT + NS_PER_DAY
}

pub fn year_month_within_limits(year: i64, month: i64) -> bool {
    if year < -271_821 || year > 275_760 {
        return false;
    }
    !(year == -271_821 && month < 4 || year == 275_760 && month > 9)
}

/// `BalanceISOYearMonth`.
pub fn balance_year_month(year: i64, month: i64) -> (i64, i64) {
    let zero_based = month - 1;
    (year + zero_based.div_euclid(12), zero_based.rem_euclid(12) + 1)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Overflow {
    Constrain,
    Reject,
}

/// `RegulateISODate`.
pub fn regulate(year: i64, month: i64, day: i64, overflow: Overflow) -> R<Date> {
    if year.abs() > 400_000 {
        return range("date is outside the supported range");
    }
    match overflow {
        Overflow::Reject => {
            if !Date::is_valid(year, month, day) {
                return range("date is not valid");
            }
            Ok(Date { year: year as i32, month: month as u8, day: day as u8 })
        }
        Overflow::Constrain => {
            if month < 1 || day < 1 {
                return range("date is not valid");
            }
            let month = month.min(12);
            let day = day.min(days_in_month(year, month));
            Ok(Date { year: year as i32, month: month as u8, day: day as u8 })
        }
    }
}

/// `CalendarDateAdd` for the ISO calendar.
pub fn add_date(date: Date, years: i64, months: i64, weeks: i64, days: i64, overflow: Overflow) -> R<Date> {
    let year = i64::from(date.year).saturating_add(years);
    let month = i64::from(date.month).saturating_add(months);
    if year.abs() > 100_000_000 || month.abs() > 1_200_000_000 {
        return range("date is outside the supported range");
    }
    let (year, month) = balance_year_month(year, month);
    let regulated = regulate(year, month, date.day.into(), overflow)?;
    let total = i128::from(regulated.epoch_days()) + i128::from(days) + 7 * i128::from(weeks);
    if total.abs() > i128::from(MAX_EPOCH_DAYS) + 1 {
        return range("date is outside the supported range");
    }
    let result = from_epoch_days(total as i64);
    if !result.within_limits() {
        return range("date is outside the supported range");
    }
    Ok(result)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DateUnit {
    Year,
    Month,
    Week,
    Day,
}

fn surpasses(sign: i64, year: i64, month: i64, day: i64, two: Date) -> bool {
    let order = (year, month, day).cmp(&(two.year.into(), two.month.into(), two.day.into()));
    sign * (order as i64) > 0
}

/// `CalendarDateUntil` for the ISO calendar: years, months, weeks and days from `one` to `two`.
pub fn date_until(one: Date, two: Date, largest: DateUnit) -> (i64, i64, i64, i64) {
    let sign = match two.cmp(&one) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => return (0, 0, 0, 0),
        std::cmp::Ordering::Greater => 1,
    };
    let (mut years, mut months) = (0, 0);
    let (one_year, one_month, one_day) = (i64::from(one.year), i64::from(one.month), i64::from(one.day));
    if largest == DateUnit::Year {
        let mut candidate = i64::from(two.year) - one_year;
        if candidate != 0 {
            candidate -= sign;
        }
        while !surpasses(sign, one_year + candidate, one_month, one_day, two) {
            years = candidate;
            candidate += sign;
        }
    }
    if matches!(largest, DateUnit::Year | DateUnit::Month) {
        let mut candidate = sign;
        let mut at = balance_year_month(one_year + years, one_month + candidate);
        while !surpasses(sign, at.0, at.1, one_day, two) {
            months = candidate;
            candidate += sign;
            at = balance_year_month(at.0, at.1 + sign);
        }
    }
    let (year, month) = balance_year_month(one_year + years, one_month + months);
    let constrained = Date { year: year as i32, month: month as u8, day: one_day.min(days_in_month(year, month)) as u8 };
    let days = two.epoch_days() - constrained.epoch_days();
    if largest == DateUnit::Week { (years, months, days / 7, days % 7) } else { (years, months, 0, days) }
}

/// `ISODateToFields` order: year, month, day compared.
pub fn compare(one: Date, two: Date) -> i32 {
    one.cmp(&two) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_days_round_trip() {
        assert_eq!(epoch_days(1970, 1, 1), 0);
        assert_eq!(epoch_days(2000, 3, 1), 11017);
        for days in (-800_000..800_000).step_by(37) {
            let date = from_epoch_days(days);
            assert_eq!(date.epoch_days(), days);
            assert!(Date::is_valid(date.year.into(), date.month.into(), date.day.into()));
        }
    }

    #[test]
    fn month_lengths() {
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(1900, 2), 28);
        assert_eq!(days_in_month(2000, 2), 29);
        assert_eq!(days_in_month(2023, 11), 30);
    }

    #[test]
    fn limits() {
        assert!(Date { year: -271_821, month: 4, day: 19 }.within_limits());
        assert!(!Date { year: -271_821, month: 4, day: 18 }.within_limits());
        assert!(Date { year: 275_760, month: 9, day: 13 }.within_limits());
        assert!(!Date { year: 275_760, month: 9, day: 14 }.within_limits());
        assert!(year_month_within_limits(-271_821, 4));
        assert!(!year_month_within_limits(-271_821, 3));
        assert!(!year_month_within_limits(275_760, 10));
    }

    #[test]
    fn until_does_not_constrain_the_start_day() {
        let one = Date { year: 2020, month: 2, day: 29 };
        let two = Date { year: 2021, month: 2, day: 28 };
        assert_eq!(date_until(one, two, DateUnit::Year), (0, 11, 0, 30));
        assert_eq!(date_until(two, one, DateUnit::Year), (0, -11, 0, -28));
        assert_eq!(date_until(one, two, DateUnit::Day), (0, 0, 0, 365));
    }

    #[test]
    fn regulating_dates() {
        assert!(regulate(2023, 2, 29, Overflow::Reject).is_err());
        let constrained = regulate(2023, 2, 30, Overflow::Constrain).ok().unwrap();
        assert_eq!((constrained.month, constrained.day), (2, 28));
        assert!(regulate(2023, 0, 1, Overflow::Constrain).is_err());
    }
}
