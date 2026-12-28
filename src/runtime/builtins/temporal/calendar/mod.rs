//! Calendars. Only `iso8601` has arithmetic; the other identifiers parse so argument checks run in spec order, then fail where calendar code would run.
use super::cx::{R, range, type_error};
use super::iso::{self, Date, DateUnit, Overflow};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Calendar {
    Iso8601,
    Other(&'static str),
}

const KNOWN: &[&str] = &["buddhist", "chinese", "coptic", "dangi", "ethioaa", "ethiopic", "gregory", "hebrew", "indian", "islamic-civil", "islamic-tbla", "islamic-umalqura", "japanese", "persian", "roc"];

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
            Calendar::Other(id) => id,
        }
    }

    /// `CanonicalizeCalendar`.
    pub fn canonical(id: &str) -> R<Calendar> {
        if id.eq_ignore_ascii_case("iso8601") {
            return Ok(Calendar::Iso8601);
        }
        match KNOWN.iter().find(|known| known.eq_ignore_ascii_case(id)) {
            Some(known) => Ok(Calendar::Other(known)),
            None => range("unknown calendar"),
        }
    }

    pub fn supported(self) -> R<Calendar> {
        match self {
            Calendar::Iso8601 => Ok(self),
            Calendar::Other(_) => range("calendar is not supported yet"),
        }
    }

    pub fn parse(id: &str) -> R<Calendar> {
        Calendar::canonical(id)?.supported()
    }

    fn has_eras(self) -> bool {
        matches!(self, Calendar::Other(id) if id != "chinese" && id != "dangi")
    }

    fn check_other(self, fields: &Fields) -> R<()> {
        if self.has_eras() && fields.era.is_some() != fields.era_year.is_some() {
            return type_error("era and eraYear go together");
        }
        range("calendar is not supported yet")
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

    pub fn date_add(self, date: Date, duration: [i64; 4], overflow: Overflow) -> R<Date> {
        iso::add_date(date, duration[0], duration[1], duration[2], duration[3], overflow)
    }

    pub fn date_until(self, one: Date, two: Date, largest: DateUnit) -> (i64, i64, i64, i64) {
        iso::date_until(one, two, largest)
    }

    pub fn year(self, date: Date) -> i64 {
        date.year.into()
    }

    pub fn month_code(self, date: Date) -> String {
        format!("M{:02}", date.month)
    }

    pub fn days_in_month(self, date: Date) -> i64 {
        iso::days_in_month(date.year.into(), date.month.into())
    }

    pub fn months_in_year(self, _: Date) -> i64 {
        12
    }

    pub fn in_leap_year(self, date: Date) -> bool {
        iso::is_leap_year(date.year.into())
    }

    pub fn to_fields(self, date: Date) -> Fields {
        Fields {
            year: Some(date.year.into()),
            month: Some(date.month.into()),
            month_code: Some(self.month_code(date)),
            day: Some(date.day.into()),
            ..Fields::default()
        }
    }

    /// `CalendarMergeFields`.
    pub fn merge_fields(self, base: &Fields, additional: &Fields) -> Fields {
        let mut merged = base.clone();
        if additional.month.is_some() || additional.month_code.is_some() {
            merged.month = None;
            merged.month_code = None;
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

    fn resolve_month(self, fields: &Fields) -> R<Option<i64>> {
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
        if self != Calendar::Iso8601 {
            self.check_other(fields)?;
        }
        let (Some(day), Some(year)) = (fields.day, fields.year) else { return type_error("date needs year, month and day") };
        let Some(month) = self.resolve_month(fields)? else { return type_error("date needs year, month and day") };
        let date = iso::regulate(year, month, day, overflow)?;
        if !date.within_limits() {
            return range("date is outside the supported range");
        }
        Ok(date)
    }

    /// `CalendarYearMonthFromFields`: the day is the first.
    pub fn year_month_from_fields(self, fields: &Fields, overflow: Overflow) -> R<Date> {
        if self != Calendar::Iso8601 {
            self.check_other(fields)?;
        }
        let Some(year) = fields.year else { return type_error("year-month needs year and month") };
        let Some(month) = self.resolve_month(fields)? else { return type_error("year-month needs year and month") };
        let regulated = iso::regulate(year, month, 1, overflow)?;
        if !iso::year_month_within_limits(regulated.year.into(), regulated.month.into()) {
            return range("year-month is outside the supported range");
        }
        Ok(regulated)
    }

    /// `CalendarMonthDayFromFields`: the year is the reference year 1972.
    pub fn month_day_from_fields(self, fields: &Fields, overflow: Overflow) -> R<Date> {
        if self != Calendar::Iso8601 {
            if fields.month_code.is_none() && fields.year.is_none() && fields.era.is_none() && fields.era_year.is_none() {
                return type_error("month-day needs monthCode or year");
            }
            self.check_other(fields)?;
        }
        let Some(day) = fields.day else { return type_error("month-day needs month and day") };
        let month = self.resolve_month(fields)?;
        let Some(month) = month else { return type_error("month-day needs month and day") };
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

