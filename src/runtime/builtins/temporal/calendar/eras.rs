//! Eras by the tables of the Intl era and monthCode proposal.
use super::Id;

const JAPANESE: [(&str, (i64, i64, i64), i64); 5] = [("reiwa", (2019, 5, 1), 2019), ("heisei", (1989, 1, 8), 1989), ("showa", (1926, 12, 25), 1926), ("taisho", (1912, 7, 30), 1912), ("meiji", (1873, 1, 1), 1868)];

pub fn has_eras(kind: Id) -> bool {
    !matches!(kind, Id::Chinese | Id::Dangi)
}

pub fn has_mid_year_eras(kind: Id) -> bool {
    kind == Id::Japanese
}

/// The era and the year in it for an arithmetic year; `iso` is the date for calendars whose eras start in mid-year.
pub fn of(kind: Id, year: i64, iso: (i64, i64, i64)) -> Option<(&'static str, i64)> {
    let before = |epoch: &'static str, negative: &'static str| if year >= 1 { (epoch, year) } else { (negative, 1 - year) };
    Some(match kind {
        Id::Chinese | Id::Dangi => return None,
        Id::Buddhist => ("be", year),
        Id::Coptic => ("am", year),
        Id::Ethioaa => ("aa", year),
        Id::Ethiopic if year >= 1 => ("am", year),
        Id::Ethiopic => ("aa", year + 5500),
        Id::Gregory => before("ce", "bce"),
        Id::Hebrew => ("am", year),
        Id::Indian => ("shaka", year),
        Id::IslamicCivil | Id::IslamicTbla | Id::IslamicUmalqura => before("ah", "bh"),
        Id::Persian => ("ap", year),
        Id::Roc => before("roc", "broc"),
        Id::Japanese => match JAPANESE.iter().find(|(_, start, _)| iso >= *start) {
            Some((era, _, offset)) => (era, year - offset + 1),
            None => before("ce", "bce"),
        },
    })
}

fn canonical(kind: Id, era: &str) -> Option<&'static str> {
    let names: &[(&str, &str)] = match kind {
        Id::Chinese | Id::Dangi => &[],
        Id::Buddhist => &[("be", "be")],
        Id::Coptic | Id::Hebrew => &[("am", "am")],
        Id::Ethioaa => &[("aa", "aa")],
        Id::Ethiopic => &[("am", "am"), ("aa", "aa")],
        Id::Gregory => &[("ce", "ce"), ("ad", "ce"), ("bce", "bce"), ("bc", "bce")],
        Id::Indian => &[("shaka", "shaka")],
        Id::IslamicCivil | Id::IslamicTbla | Id::IslamicUmalqura => &[("ah", "ah"), ("bh", "bh")],
        Id::Persian => &[("ap", "ap")],
        Id::Roc => &[("roc", "roc"), ("broc", "broc")],
        Id::Japanese => &[("ce", "ce"), ("ad", "ce"), ("bce", "bce"), ("bc", "bce"), ("reiwa", "reiwa"), ("heisei", "heisei"), ("showa", "showa"), ("taisho", "taisho"), ("meiji", "meiji")],
    };
    names.iter().find(|(name, _)| *name == era).map(|(_, canonical)| *canonical)
}

/// `CalendarDateArithmeticYearForEraYear`; `None` for an era the calendar does not have.
pub fn arithmetic_year(kind: Id, era: &str, era_year: i64) -> Option<i64> {
    let era = canonical(kind, era)?;
    Some(match era {
        "bce" | "bh" | "broc" => 1 - era_year,
        "aa" if kind == Id::Ethiopic => era_year - 5500,
        _ => match JAPANESE.iter().find(|(name, ..)| *name == era) {
            Some((_, _, offset)) if kind == Id::Japanese => offset + era_year - 1,
            _ => era_year,
        },
    })
}
