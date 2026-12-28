//! Solar calendars with a fixed rule.
use super::super::iso;
use super::model::Model;

/// The Gregorian months and days under another year count: `year = iso year + delta`.
pub struct IsoYears(pub i64);

impl Model for IsoYears {
    fn year_start(&self, year: i64) -> i64 {
        iso::epoch_days(year - self.0, 1, 1)
    }
    fn months_in_year(&self, _: i64) -> i64 {
        12
    }
    fn days_in_month(&self, year: i64, month: i64) -> i64 {
        iso::days_in_month(year - self.0, month)
    }
    fn is_leap(&self, year: i64) -> bool {
        iso::is_leap_year(year - self.0)
    }
    fn year_guess(&self, days: i64) -> i64 {
        i64::from(iso::from_epoch_days(days).year) + self.0
    }
}

/// Coptic and Ethiopic: twelve months of thirty days and a short thirteenth, every fourth year long.
pub struct Alexandrian {
    pub epoch: i64,
    pub shift: i64,
}

impl Model for Alexandrian {
    fn year_start(&self, year: i64) -> i64 {
        let year = year - self.shift;
        self.epoch - 1 + 365 * (year - 1) + year.div_euclid(4) + 1
    }
    fn months_in_year(&self, _: i64) -> i64 {
        13
    }
    fn days_in_month(&self, year: i64, month: i64) -> i64 {
        if month < 13 { 30 } else { 5 + i64::from(self.is_leap(year)) }
    }
    fn is_leap(&self, year: i64) -> bool {
        (year - self.shift).rem_euclid(4) == 3
    }
    fn year_guess(&self, days: i64) -> i64 {
        (days - self.epoch).div_euclid(1461) * 4 + 1 + self.shift
    }
}

/// The Indian national calendar: Gregorian leap years, Chaitra starting on March 22 (21 in a leap year).
pub struct Indian;

impl Model for Indian {
    fn year_start(&self, year: i64) -> i64 {
        iso::epoch_days(year + 78, 3, if self.is_leap(year) { 21 } else { 22 })
    }
    fn months_in_year(&self, _: i64) -> i64 {
        12
    }
    fn days_in_month(&self, year: i64, month: i64) -> i64 {
        match month {
            1 => 30 + i64::from(self.is_leap(year)),
            2..=6 => 31,
            _ => 30,
        }
    }
    fn is_leap(&self, year: i64) -> bool {
        iso::is_leap_year(year + 78)
    }
    fn year_guess(&self, days: i64) -> i64 {
        i64::from(iso::from_epoch_days(days).year) - 78
    }
}

/// The Solar Hijri calendar by the 33-year rule.
pub struct Persian;

impl Model for Persian {
    fn year_start(&self, year: i64) -> i64 {
        -492_268 + 365 * (year - 1) + (8 * year + 21).div_euclid(33)
    }
    fn months_in_year(&self, _: i64) -> i64 {
        12
    }
    fn days_in_month(&self, year: i64, month: i64) -> i64 {
        match month {
            1..=6 => 31,
            7..=11 => 30,
            _ => 29 + i64::from(self.is_leap(year)),
        }
    }
    fn is_leap(&self, year: i64) -> bool {
        (25 * year + 11).rem_euclid(33) < 8
    }
    fn year_guess(&self, days: i64) -> i64 {
        i64::from(iso::from_epoch_days(days).year) - 621
    }
}
