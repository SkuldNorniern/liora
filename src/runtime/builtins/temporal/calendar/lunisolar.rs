use super::astro::Sky;
use super::model::Model;
use super::tables::{CHINESE_FIRST, DANGI_FIRST};
use super::tables;
use crate::runtime::builtins::temporal::iso;

pub struct Layout {
    pub start: i64,
    pub count: i64,
    /// The number of the month the leap month follows; zero without one.
    pub leap: i64,
    /// Bit `n` is set when month `n + 1` has thirty days.
    pub longs: u32,
}

/// Chinese and Korean years: tabulated for the years the sources cover, a computed approximation outside.
pub struct Lunisolar {
    table: &'static [u32],
    first: i64,
    sky: Sky,
    /// Before the table: Korean years follow the Chinese month starts, as ICU's do.
    early: Sky,
}

pub static CHINESE: Lunisolar = Lunisolar { table: &tables::CHINESE, first: CHINESE_FIRST, sky: Sky(8.0), early: Sky(8.0) };
pub static DANGI: Lunisolar = Lunisolar { table: &tables::DANGI, first: DANGI_FIRST, sky: Sky(9.0), early: Sky(8.0) };

impl Lunisolar {
    fn layout(&self, year: i64) -> Layout {
        match year.checked_sub(self.first).and_then(|index| usize::try_from(index).ok()).and_then(|index| self.table.get(index)) {
            Some(&row) => Layout { start: iso::epoch_days(year, 1, 21) + i64::from(row >> 17), count: 12 + i64::from(row >> 13 & 15 != 0), leap: i64::from(row >> 13 & 15), longs: row & 0x1fff },
            None => if year < self.first { &self.early } else { &self.sky }.year(year),
        }
    }
}

impl Model for Lunisolar {
    fn year_start(&self, year: i64) -> i64 {
        self.layout(year).start
    }
    fn months_in_year(&self, year: i64) -> i64 {
        self.layout(year).count
    }
    fn days_in_month(&self, year: i64, month: i64) -> i64 {
        29 + i64::from(self.layout(year).longs >> (month - 1) & 1)
    }
    fn is_leap(&self, year: i64) -> bool {
        self.layout(year).leap != 0
    }
    fn year_guess(&self, days: i64) -> i64 {
        i64::from(iso::from_epoch_days(days).year)
    }
    fn leap_after(&self, year: i64) -> Option<i64> {
        Some(self.layout(year).leap).filter(|leap| *leap != 0)
    }
    fn from_days(&self, days: i64) -> super::model::Ymd {
        let mut year = self.year_guess(days);
        let mut layout = self.layout(year);
        while layout.start > days {
            year -= 1;
            layout = self.layout(year);
        }
        loop {
            let next = self.layout(year + 1);
            if next.start > days {
                break;
            }
            year += 1;
            layout = next;
        }
        let mut left = days - layout.start;
        for month in 1..=layout.count {
            let length = 29 + i64::from(layout.longs >> (month - 1) & 1);
            if left < length {
                return super::model::Ymd { year, month, day: left + 1 };
            }
            left -= length;
        }
        super::model::Ymd { year, month: layout.count, day: left + 1 }
    }
    fn to_days(&self, year: i64, month: i64, day: i64) -> i64 {
        let layout = self.layout(year);
        layout.start + (1..month).map(|m| 29 + i64::from(layout.longs >> (m - 1) & 1)).sum::<i64>() + day - 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn months_start_on_the_day_of_new_moons_near_midnight() {
        for (lunisolar, iso_day, month) in [(&CHINESE, (2018, 11, 8), 10), (&CHINESE, (2057, 9, 28), 9), (&DANGI, (2017, 2, 26), 2), (&DANGI, (2051, 11, 3), 10), (&DANGI, (2097, 1, 13), 13)] {
            let found = lunisolar.from_days(iso::epoch_days(iso_day.0, iso_day.1, iso_day.2));
            assert_eq!((found.month, found.day), (month, 1), "{iso_day:?}");
        }
    }

    #[test]
    fn approximation_meets_the_tables_at_their_edges() {
        for (lunisolar, last) in [(&CHINESE, 2100), (&DANGI, 2100)] {
            for (year, sky) in [(lunisolar.first, &lunisolar.early), (last, &lunisolar.sky)] {
                let table = lunisolar.layout(year);
                let computed = sky.year(year);
                assert_eq!((table.start, table.count, table.leap), (computed.start, computed.count, computed.leap), "year {year}");
            }
        }
    }
}
