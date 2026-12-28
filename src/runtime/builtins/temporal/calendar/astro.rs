//! Mean-element approximations of the moon and the sun, enough to lay out lunisolar years outside the tables (Meeus, Astronomical Algorithms, chapters 25 and 49).
use super::lunisolar::Layout;

const JD_EPOCH: f64 = 2_440_587.5;

/// The quadratic and higher terms are fits for a few centuries around 2000; past this many centuries they stay put, so months and solar terms keep one pace at any year.
const SECULAR_LIMIT: f64 = 100.0;

fn sin(degrees: f64) -> f64 {
    degrees.to_radians().sin()
}

fn new_moon_jd(k: f64) -> f64 {
    let t = (k / 1236.85).clamp(-SECULAR_LIMIT, SECULAR_LIMIT);
    let jde = 2_451_550.097_66 + 29.530_588_861 * k + 0.000_154_37 * t * t - 0.000_000_15 * t.powi(3) + 0.000_000_000_73 * t.powi(4);
    let e = 1.0 - 0.002_516 * t - 0.000_007_4 * t * t;
    let m = 2.5534 + 29.105_356_7 * k - 0.000_001_4 * t * t;
    let mp = 201.5643 + 385.816_935_28 * k + 0.010_758_2 * t * t + 0.000_012_38 * t.powi(3);
    let f = 160.7108 + 390.670_502_84 * k - 0.001_611_8 * t * t - 0.000_002_27 * t.powi(3);
    let o = 124.7746 - 1.563_755_88 * k + 0.002_067_2 * t * t;
    let correction = -0.4072 * sin(mp)
        + 0.17241 * e * sin(m)
        + 0.01608 * sin(2.0 * mp)
        + 0.01039 * sin(2.0 * f)
        + 0.00739 * e * sin(mp - m)
        - 0.00514 * e * sin(mp + m)
        + 0.00208 * e * e * sin(2.0 * m)
        - 0.00111 * sin(mp - 2.0 * f)
        - 0.00057 * sin(mp + 2.0 * f)
        + 0.00056 * e * sin(2.0 * mp + m)
        - 0.00042 * sin(3.0 * mp)
        + 0.00042 * e * sin(m + 2.0 * f)
        + 0.00038 * e * sin(m - 2.0 * f)
        - 0.00024 * e * sin(2.0 * mp - m)
        - 0.00017 * sin(o);
    jde + correction
}

fn sun_longitude(jd: f64) -> f64 {
    let t = (jd - 2_451_545.0) / 36_525.0;
    let mean = 280.46646 + 36_000.76983 * t;
    let anomaly = 357.52911 + 35_999.05029 * t;
    let centre = (1.914_602 - 0.004_817 * t) * sin(anomaly) + 0.019_993 * sin(2.0 * anomaly) + 0.000_289 * sin(3.0 * anomaly);
    (mean + centre - 0.00569 - 0.00478 * sin(125.04 - 1934.136 * t)).rem_euclid(360.0)
}

fn wrap(degrees: f64) -> f64 {
    (degrees + 180.0).rem_euclid(360.0) - 180.0
}

fn solstice_jd(year: i64) -> f64 {
    let mut jd = 2_451_899.07 + 365.2422 * (year - 2000) as f64;
    for _ in 0..4 {
        jd += wrap(270.0 - sun_longitude(jd)) / 0.98565;
    }
    jd
}

/// Lunar months and solar terms as seen from a time zone `zone` hours east of Greenwich.
pub struct Sky(pub f64);

impl Sky {
    fn new_moon(&self, k: i64) -> i64 {
        (new_moon_jd(k as f64) - JD_EPOCH + self.0 / 24.0).floor() as i64
    }

    fn month_of(&self, day: i64) -> i64 {
        let mut k = ((day as f64 + JD_EPOCH - 2_451_550.097_66) / 29.530_588_861).floor() as i64;
        while self.new_moon(k) > day {
            k -= 1;
        }
        while self.new_moon(k + 1) <= day {
            k += 1;
        }
        k
    }

    fn day_start(&self, day: i64) -> f64 {
        day as f64 + JD_EPOCH - self.0 / 24.0
    }

    fn has_principal_term(&self, k: i64) -> bool {
        let from = sun_longitude(self.day_start(self.new_moon(k)));
        let step = wrap(sun_longitude(self.day_start(self.new_moon(k + 1))) - from).rem_euclid(360.0);
        ((from + step) / 30.0).floor() > (from / 30.0).floor()
    }

    fn winter_month(&self, year: i64) -> i64 {
        self.month_of((solstice_jd(year) - JD_EPOCH + self.0 / 24.0).floor() as i64)
    }

    fn new_year_month(&self, year: i64) -> i64 {
        let (before, after) = (self.winter_month(year - 1), self.winter_month(year));
        if after - before == 13 && (!self.has_principal_term(before + 1) || !self.has_principal_term(before + 2)) { before + 3 } else { before + 2 }
    }

    pub fn year(&self, year: i64) -> Layout {
        let (first, next) = (self.new_year_month(year), self.new_year_month(year + 1));
        let count = (next - first).clamp(12, 13);
        let mut longs = 0;
        for index in 0..count {
            if self.new_moon(first + index + 1) - self.new_moon(first + index) == 30 {
                longs |= 1 << index;
            }
        }
        let leap = if count == 13 { (first..next).position(|k| !self.has_principal_term(k)).unwrap_or(12) as i64 } else { 0 };
        Layout { start: self.new_moon(first), count, leap, longs }
    }
}
