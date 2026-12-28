use super::model::Model;
use super::tables::{UMALQURA, UMALQURA_FIRST};

/// The tabular calendar: thirty-year cycle, epoch given as the first day of year 1.
pub struct Tabular(pub i64);

impl Model for Tabular {
    fn year_start(&self, year: i64) -> i64 {
        self.0 + 354 * (year - 1) + (3 + 11 * year).div_euclid(30)
    }
    fn months_in_year(&self, _: i64) -> i64 {
        12
    }
    fn days_in_month(&self, year: i64, month: i64) -> i64 {
        if month % 2 == 1 || (month == 12 && self.is_leap(year)) { 30 } else { 29 }
    }
    fn is_leap(&self, year: i64) -> bool {
        (14 + 11 * year).rem_euclid(30) < 11
    }
    fn year_guess(&self, days: i64) -> i64 {
        ((days - self.0) * 30).div_euclid(10_631) + 1
    }
}

const CIVIL: Tabular = Tabular(-492_148);

/// Umm al-Qura: the tabulated years, the civil rule for the others.
pub struct UmmAlQura;

pub static UMALQURA_MODEL: UmmAlQura = UmmAlQura;

fn row(year: i64) -> Option<i64> {
    let index = usize::try_from(year.checked_sub(UMALQURA_FIRST)?).ok()?;
    UMALQURA.get(index).map(|row| i64::from(*row))
}

impl Model for UmmAlQura {
    fn year_start(&self, year: i64) -> i64 {
        CIVIL.year_start(year) + row(year).map_or(0, |row| (row >> 12) - 3)
    }
    fn months_in_year(&self, _: i64) -> i64 {
        12
    }
    fn days_in_month(&self, year: i64, month: i64) -> i64 {
        match row(year) {
            Some(row) => 29 + (row >> (month - 1) & 1),
            None => CIVIL.days_in_month(year, month),
        }
    }
    fn is_leap(&self, year: i64) -> bool {
        self.days_in_year(year) > 354
    }
    fn year_guess(&self, days: i64) -> i64 {
        CIVIL.year_guess(days)
    }
}
