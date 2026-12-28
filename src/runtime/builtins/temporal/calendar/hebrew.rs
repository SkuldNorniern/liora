use super::model::Model;

const EPOCH: i64 = -2_092_590;

pub struct Hebrew;

fn elapsed_days(year: i64) -> i64 {
    let months = (235 * year - 234).div_euclid(19);
    let parts = 12_084 + 13_753 * months;
    let days = 29 * months + parts.div_euclid(25_920);
    if (3 * (days + 1)).rem_euclid(7) < 3 { days + 1 } else { days }
}

impl Model for Hebrew {
    fn year_start(&self, year: i64) -> i64 {
        let (before, now, after) = (elapsed_days(year - 1), elapsed_days(year), elapsed_days(year + 1));
        let correction = if after - now == 356 {
            2
        } else if now - before == 382 {
            1
        } else {
            0
        };
        EPOCH + now + correction
    }
    fn months_in_year(&self, year: i64) -> i64 {
        12 + i64::from(self.is_leap(year))
    }
    fn days_in_month(&self, year: i64, month: i64) -> i64 {
        let named = if !self.is_leap(year) && month >= 6 { month + 1 } else { month };
        let length = self.days_in_year(year) % 10;
        match named {
            1 | 5 | 6 | 8 | 10 | 12 => 30,
            2 => 29 + i64::from(length == 5),
            3 => 30 - i64::from(length == 3),
            _ => 29,
        }
    }
    fn is_leap(&self, year: i64) -> bool {
        (7 * year + 1).rem_euclid(19) < 7
    }
    fn year_guess(&self, days: i64) -> i64 {
        ((days - EPOCH) * 98_496).div_euclid(35_975_351) + 1
    }
    fn leap_after(&self, year: i64) -> Option<i64> {
        self.is_leap(year).then_some(5)
    }
    fn leap_forward(&self) -> bool {
        true
    }
}
