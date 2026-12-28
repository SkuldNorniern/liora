//! Calendars: `iso8601` has its own arithmetic in `iso`; every other calendar is a `Model` that the generic code in `dates` and `fields` runs over.
mod astro;
mod dates;
mod eras;
mod fields;
mod hebrew;
mod islamic;
mod lunisolar;
mod model;
mod solar;
mod tables;

use super::cx::{R, range};
use super::iso::{self, Date, DateUnit, Overflow};
use crate::runtime::{JsStr, Value};
use model::Model;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Id {
    Buddhist,
    Chinese,
    Coptic,
    Dangi,
    Ethioaa,
    Ethiopic,
    Gregory,
    Hebrew,
    Indian,
    IslamicCivil,
    IslamicTbla,
    IslamicUmalqura,
    Japanese,
    Persian,
    Roc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Calendar {
    Iso8601,
    Other(Id),
}

const NAMES: &[(&str, Id)] = &[
    ("buddhist", Id::Buddhist),
    ("chinese", Id::Chinese),
    ("coptic", Id::Coptic),
    ("dangi", Id::Dangi),
    ("ethioaa", Id::Ethioaa),
    ("ethiopic-amete-alem", Id::Ethioaa),
    ("ethiopic", Id::Ethiopic),
    ("gregory", Id::Gregory),
    ("hebrew", Id::Hebrew),
    ("indian", Id::Indian),
    ("islamic-civil", Id::IslamicCivil),
    ("islamicc", Id::IslamicCivil),
    ("islamic-tbla", Id::IslamicTbla),
    ("islamic-umalqura", Id::IslamicUmalqura),
    ("japanese", Id::Japanese),
    ("persian", Id::Persian),
    ("roc", Id::Roc),
];

impl Id {
    fn name(self) -> &'static str {
        NAMES.iter().find(|(_, id)| *id == self).map_or("", |(name, _)| name)
    }

    fn model(self) -> &'static dyn Model {
        static BUDDHIST: solar::IsoYears = solar::IsoYears(543);
        static GREGORY: solar::IsoYears = solar::IsoYears(0);
        static ROC: solar::IsoYears = solar::IsoYears(-1911);
        static COPTIC: solar::Alexandrian = solar::Alexandrian { epoch: -615_558, shift: 0 };
        static ETHIOPIC: solar::Alexandrian = solar::Alexandrian { epoch: -716_367, shift: 0 };
        static ETHIOAA: solar::Alexandrian = solar::Alexandrian { epoch: -716_367, shift: 5500 };
        static CIVIL: islamic::Tabular = islamic::Tabular(-492_148);
        static TBLA: islamic::Tabular = islamic::Tabular(-492_149);
        match self {
            Id::Buddhist => &BUDDHIST,
            Id::Chinese => &lunisolar::CHINESE,
            Id::Coptic => &COPTIC,
            Id::Dangi => &lunisolar::DANGI,
            Id::Ethioaa => &ETHIOAA,
            Id::Ethiopic => &ETHIOPIC,
            Id::Gregory | Id::Japanese => &GREGORY,
            Id::Hebrew => &hebrew::Hebrew,
            Id::Indian => &solar::Indian,
            Id::IslamicCivil => &CIVIL,
            Id::IslamicTbla => &TBLA,
            Id::IslamicUmalqura => &islamic::UMALQURA_MODEL,
            Id::Persian => &solar::Persian,
            Id::Roc => &ROC,
        }
    }
}

/// Calendar fields as read from a property bag, each only when it was present.
#[derive(Clone, Debug, Default)]
pub struct Fields {
    pub year: Option<i64>,
    pub month: Option<i64>,
    pub month_code: Option<String>,
    pub day: Option<i64>,
    pub era: Option<String>,
    pub era_year: Option<i64>,
    pub time: [Option<i64>; 6],
    pub offset: Option<String>,
    pub time_zone: Option<String>,
}

/// Which calendar fields an operation reads.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Date,
    YearMonth,
    MonthDay,
}

impl Calendar {
    pub fn id(self) -> &'static str {
        match self {
            Calendar::Iso8601 => "iso8601",
            Calendar::Other(id) => id.name(),
        }
    }

    /// `CanonicalizeCalendar`.
    pub fn canonical(id: &str) -> R<Calendar> {
        if id.eq_ignore_ascii_case("iso8601") {
            return Ok(Calendar::Iso8601);
        }
        match NAMES.iter().find(|(name, _)| name.eq_ignore_ascii_case(id)) {
            Some((_, id)) => Ok(Calendar::Other(*id)),
            None => range("unknown calendar"),
        }
    }

    pub fn parse(id: &str) -> R<Calendar> {
        Calendar::canonical(id)
    }

    fn other(self) -> Option<(Id, &'static dyn Model)> {
        match self {
            Calendar::Iso8601 => None,
            Calendar::Other(id) => Some((id, id.model())),
        }
    }

    fn has_eras(self) -> bool {
        matches!(self, Calendar::Other(id) if eras::has_eras(id))
    }

    /// The calendar fields of `kind` by name, in the order they are read.
    pub fn field_names(self, kind: Kind) -> &'static [&'static str] {
        match (kind, self.has_eras()) {
            (Kind::Date | Kind::MonthDay, false) => &["day", "month", "monthCode", "year"],
            (Kind::YearMonth, false) => &["month", "monthCode", "year"],
            (Kind::Date | Kind::MonthDay, true) => &["day", "era", "eraYear", "month", "monthCode", "year"],
            (Kind::YearMonth, true) => &["era", "eraYear", "month", "monthCode", "year"],
        }
    }

    /// The names that read a year.
    pub fn year_names(self) -> &'static [&'static str] {
        if self.has_eras() { &["era", "eraYear", "year"] } else { &["year"] }
    }

    /// The names of `kind` together with `extra`, in the order they are read.
    pub fn names_with(self, kind: Kind, extra: &[&'static str]) -> Vec<&'static str> {
        let mut names = self.field_names(kind).to_vec();
        names.extend_from_slice(extra);
        names.sort_unstable();
        names
    }

    pub fn date_add(self, date: Date, duration: [i64; 4], overflow: Overflow) -> R<Date> {
        match self.other() {
            None => iso::add_date(date, duration[0], duration[1], duration[2], duration[3], overflow),
            Some((_, model)) => dates::add(model, date, duration, overflow),
        }
    }

    pub fn date_until(self, one: Date, two: Date, largest: DateUnit) -> (i64, i64, i64, i64) {
        match self.other() {
            None => iso::date_until(one, two, largest),
            Some((_, model)) => dates::until(model, one, two, largest),
        }
    }

    fn ymd(model: &dyn Model, date: Date) -> model::Ymd {
        model.from_days(date.epoch_days())
    }

    pub fn year(self, date: Date) -> i64 {
        match self.other() {
            None => date.year.into(),
            Some((_, model)) => Self::ymd(model, date).year,
        }
    }

    pub fn month(self, date: Date) -> i64 {
        match self.other() {
            None => date.month.into(),
            Some((_, model)) => Self::ymd(model, date).month,
        }
    }

    pub fn day(self, date: Date) -> i64 {
        match self.other() {
            None => date.day.into(),
            Some((_, model)) => Self::ymd(model, date).day,
        }
    }

    pub fn month_code(self, date: Date) -> String {
        match self.other() {
            None => format!("M{:02}", date.month),
            Some((_, model)) => {
                let parts = Self::ymd(model, date);
                let (number, leap) = model.month_code(parts.year, parts.month);
                format!("M{number:02}{}", if leap { "L" } else { "" })
            }
        }
    }

    pub fn era(self, date: Date) -> Option<&'static str> {
        let (id, model) = self.other()?;
        let year = Self::ymd(model, date).year;
        eras::of(id, year, (date.year.into(), date.month.into(), date.day.into())).map(|(era, _)| era)
    }

    pub fn era_year(self, date: Date) -> Option<i64> {
        let (id, model) = self.other()?;
        let year = Self::ymd(model, date).year;
        eras::of(id, year, (date.year.into(), date.month.into(), date.day.into())).map(|(_, year)| year)
    }

    pub fn era_value(self, date: Date) -> Value {
        self.era(date).map_or(Value::Undefined, |era| Value::String(JsStr::from(era)))
    }

    pub fn era_year_value(self, date: Date) -> Value {
        self.era_year(date).map_or(Value::Undefined, |year| crate::runtime::builtins::number_to_value(year as f64))
    }

    pub fn days_in_month(self, date: Date) -> i64 {
        match self.other() {
            None => iso::days_in_month(date.year.into(), date.month.into()),
            Some((_, model)) => {
                let parts = Self::ymd(model, date);
                model.days_in_month(parts.year, parts.month)
            }
        }
    }

    pub fn days_in_year(self, date: Date) -> i64 {
        match self.other() {
            None => iso::days_in_year(date.year.into()),
            Some((_, model)) => model.days_in_year(Self::ymd(model, date).year),
        }
    }

    pub fn day_of_year(self, date: Date) -> i64 {
        match self.other() {
            None => date.day_of_year(),
            Some((_, model)) => date.epoch_days() - model.year_start(Self::ymd(model, date).year) + 1,
        }
    }

    pub fn months_in_year(self, date: Date) -> i64 {
        match self.other() {
            None => 12,
            Some((_, model)) => model.months_in_year(Self::ymd(model, date).year),
        }
    }

    pub fn in_leap_year(self, date: Date) -> bool {
        match self.other() {
            None => iso::is_leap_year(date.year.into()),
            Some((_, model)) => model.is_leap(Self::ymd(model, date).year),
        }
    }

    /// The week of the year and its year: only the ISO calendar numbers weeks.
    pub fn week_of_year(self, date: Date) -> Option<(i64, i64)> {
        (self == Calendar::Iso8601).then(|| date.week_of_year())
    }

    pub fn to_fields(self, date: Date) -> Fields {
        Fields { year: Some(self.year(date)), month_code: Some(self.month_code(date)), day: Some(self.day(date)), ..Fields::default() }
    }

    /// `CalendarMergeFields`.
    pub fn merge_fields(self, base: &Fields, additional: &Fields) -> Fields {
        let mut merged = base.clone();
        let (era, mid_year) = match self.other() {
            Some((id, _)) => (eras::has_eras(id), eras::has_mid_year_eras(id)),
            None => (false, false),
        };
        let month = additional.month.is_some() || additional.month_code.is_some();
        if month {
            merged.month = None;
            merged.month_code = None;
        }
        if era && (additional.era.is_some() || additional.era_year.is_some() || additional.year.is_some()) {
            merged.era = None;
            merged.era_year = None;
            merged.year = None;
        }
        if mid_year && (month || additional.day.is_some()) {
            merged.era = None;
            merged.era_year = None;
        }
        macro_rules! overlay {
            ($($field:ident),*) => { $(if additional.$field.is_some() { merged.$field = additional.$field.clone(); })* };
        }
        overlay!(year, month, month_code, day, era, era_year, offset, time_zone);
        for index in 0..6 {
            if additional.time[index].is_some() {
                merged.time[index] = additional.time[index];
            }
        }
        merged
    }

    fn iso_month(fields: &Fields) -> R<Option<i64>> {
        let from_code = match &fields.month_code {
            Some(code) => {
                let bytes = code.as_bytes();
                if bytes.len() != 3 || bytes[0] != b'M' || !bytes[1].is_ascii_digit() || !bytes[2].is_ascii_digit() {
                    return range("invalid monthCode");
                }
                let month = i64::from(bytes[1] - b'0') * 10 + i64::from(bytes[2] - b'0');
                if !(1..=12).contains(&month) {
                    return range("monthCode is not valid for this calendar");
                }
                Some(month)
            }
            None => None,
        };
        match (from_code, fields.month) {
            (Some(code), Some(month)) if code != month => range("month and monthCode do not agree"),
            (Some(code), _) => Ok(Some(code)),
            (None, month) => Ok(month),
        }
    }

    /// `CalendarDateFromFields`.
    pub fn date_from_fields(self, fields: &Fields, overflow: Overflow) -> R<Date> {
        if let Some((id, model)) = self.other() {
            let resolved = fields::resolve(id, model, fields, Kind::Date)?;
            return fields::date_to_iso(model, &resolved, overflow, true);
        }
        let (Some(day), Some(year)) = (fields.day, fields.year) else { return super::cx::type_error("date needs year, month and day") };
        let Some(month) = Self::iso_month(fields)? else { return super::cx::type_error("date needs year, month and day") };
        let date = iso::regulate(year, month, day, overflow)?;
        if !date.within_limits() {
            return range("date is outside the supported range");
        }
        Ok(date)
    }

    /// `CalendarYearMonthFromFields`: the day is the first.
    pub fn year_month_from_fields(self, fields: &Fields, overflow: Overflow) -> R<Date> {
        let regulated = if let Some((id, model)) = self.other() {
            let mut fields = fields.clone();
            fields.day = Some(1);
            let resolved = fields::resolve(id, model, &fields, Kind::YearMonth)?;
            fields::date_to_iso(model, &resolved, overflow, false)?
        } else {
            let Some(year) = fields.year else { return super::cx::type_error("year-month needs year and month") };
            let Some(month) = Self::iso_month(fields)? else { return super::cx::type_error("year-month needs year and month") };
            iso::regulate(year, month, 1, overflow)?
        };
        if !iso::year_month_within_limits(regulated.year.into(), regulated.month.into()) {
            return range("year-month is outside the supported range");
        }
        Ok(regulated)
    }

    /// `CalendarMonthDayFromFields`: the reference year is 1972 for the ISO calendar.
    pub fn month_day_from_fields(self, fields: &Fields, overflow: Overflow) -> R<Date> {
        if let Some((id, model)) = self.other() {
            let resolved = fields::resolve(id, model, fields, Kind::MonthDay)?;
            return fields::month_day_to_iso(id, model, &resolved, overflow);
        }
        let Some(day) = fields.day else { return super::cx::type_error("month-day needs month and day") };
        let Some(month) = Self::iso_month(fields)? else { return super::cx::type_error("month-day needs month and day") };
        let year = fields.year.map_or(1972, i64::from);
        let (month, day) = match overflow {
            Overflow::Reject if !iso::Date::is_valid(year, month, day) => return range("date is not valid"),
            Overflow::Constrain if month < 1 || day < 1 => return range("date is not valid"),
            Overflow::Constrain => {
                let month = month.min(12);
                (month, day.min(iso::days_in_month(year, month)))
            }
            Overflow::Reject => (month, day),
        };
        Ok(Date { year: 1972, month: month as u8, day: day as u8 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_model_round_trips_days() {
        for (name, id) in NAMES {
            let model = id.model();
            for days in (-800_000..800_000).step_by(7) {
                let ymd = model.from_days(days);
                assert!((1..=model.months_in_year(ymd.year)).contains(&ymd.month), "{name} month at {days}");
                assert!((1..=model.days_in_month(ymd.year, ymd.month)).contains(&ymd.day), "{name} day at {days}");
                assert_eq!(model.to_days(ymd.year, ymd.month, ymd.day), days, "{name} at {days}");
            }
        }
    }

    #[test]
    fn years_are_contiguous_and_as_long_as_their_months() {
        for (name, id) in NAMES {
            let model = id.model();
            for year in (1..3000).chain(-300..0) {
                let length: i64 = (1..=model.months_in_year(year)).map(|month| model.days_in_month(year, month)).sum();
                assert_eq!(model.year_start(year + 1) - model.year_start(year), length, "{name} year {year}");
                assert_eq!(model.days_in_year(year), length, "{name} year {year}");
            }
        }
    }

    #[test]
    fn extreme_years_tile_without_gaps() {
        for (name, id) in NAMES {
            let model = id.model();
            for year in (-272_000..-271_700).chain(271_700..272_000).chain([-50_000, 123_457, 500_001]) {
                let length: i64 = (1..=model.months_in_year(year)).map(|month| model.days_in_month(year, month)).sum();
                assert_eq!(model.year_start(year + 1) - model.year_start(year), length, "{name} year {year}");
                assert!((12..=13).contains(&model.months_in_year(year)), "{name} year {year}");
            }
        }
    }

    #[test]
    fn extreme_years_stay_cheap() {
        for (_, id) in NAMES {
            let model = id.model();
            for year in [-271_821, 271_821, 1_000_000] {
                let start = model.year_start(year);
                let ymd = model.from_days(start);
                assert_eq!((ymd.year, ymd.month, ymd.day), (year, 1, 1));
            }
        }
    }
}
