//! What a non-ISO calendar provides; dates, month codes and arithmetic derive from it.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ymd {
    pub year: i64,
    pub month: i64,
    pub day: i64,
}

/// Days are counted from 1970-01-01, months from 1 within the year, leap months in place.
pub trait Model: Sync {
    fn year_start(&self, year: i64) -> i64;
    fn months_in_year(&self, year: i64) -> i64;
    fn days_in_month(&self, year: i64, month: i64) -> i64;
    fn is_leap(&self, year: i64) -> bool;
    /// A year that is at most one off for the day.
    fn year_guess(&self, days: i64) -> i64;
    /// The number of the month a leap month follows, in a year that has one.
    fn leap_after(&self, _year: i64) -> Option<i64> {
        None
    }

    /// Whether a leap month missing from a year moves to the month after it, not before.
    fn leap_forward(&self) -> bool {
        false
    }

    fn from_days(&self, days: i64) -> Ymd {
        let mut year = self.year_guess(days);
        while self.year_start(year) > days {
            year -= 1;
        }
        while self.year_start(year + 1) <= days {
            year += 1;
        }
        let mut left = days - self.year_start(year);
        let mut month = 1;
        loop {
            let length = self.days_in_month(year, month);
            if left < length {
                return Ymd { year, month, day: left + 1 };
            }
            left -= length;
            month += 1;
        }
    }

    fn to_days(&self, year: i64, month: i64, day: i64) -> i64 {
        let before: i64 = (1..month).map(|m| self.days_in_month(year, m)).sum();
        self.year_start(year) + before + day - 1
    }

    fn days_in_year(&self, year: i64) -> i64 {
        self.year_start(year + 1) - self.year_start(year)
    }

    /// The month number and whether it is a leap month.
    fn month_code(&self, year: i64, month: i64) -> (i64, bool) {
        match self.leap_after(year) {
            Some(after) if month == after + 1 => (after, true),
            Some(after) if month > after + 1 => (month - 1, false),
            _ => (month, false),
        }
    }

    fn ordinal(&self, year: i64, number: i64, leap: bool) -> Option<i64> {
        let after = self.leap_after(year);
        if leap {
            return (after == Some(number)).then_some(number + 1);
        }
        if number < 1 || number > self.months_in_year(year) - i64::from(after.is_some()) {
            return None;
        }
        Some(number + i64::from(after.is_some_and(|after| number > after)))
    }
}
