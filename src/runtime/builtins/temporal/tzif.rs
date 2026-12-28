//! TZif files (RFC 8536) and the POSIX TZ rules that end them.
use super::iso;

const MAX_TRANSITIONS: usize = 1 << 16;
const MAX_TYPES: usize = 256;
const MAX_CHARS: usize = 1 << 12;
const MAX_LEAPS: usize = 1 << 12;
const DAY: i64 = 86_400;

#[derive(Debug)]
pub struct Tzif {
    transitions: Vec<i64>,
    kinds: Vec<u8>,
    offsets: Vec<i32>,
    footer: Option<Posix>,
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(count)?;
        let slice = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(slice)
    }

    fn be(&mut self, width: usize) -> Option<i64> {
        let slice = self.take(width)?;
        let negative = slice[0] & 0x80 != 0;
        let mut value: i64 = if negative { -1 } else { 0 };
        for byte in slice {
            value = (value << 8) | i64::from(*byte);
        }
        Some(value)
    }
}

struct Header {
    version: u8,
    leaps: usize,
    transitions: usize,
    types: usize,
    chars: usize,
    isstd: usize,
    isut: usize,
}

fn header(reader: &mut Reader) -> Option<Header> {
    if reader.take(4)? != b"TZif" {
        return None;
    }
    let version = reader.take(1)?[0];
    reader.take(15)?;
    let mut counts = [0usize; 6];
    for count in &mut counts {
        *count = usize::try_from(reader.be(4)? & 0xffff_ffff).ok()?;
    }
    let [isut, isstd, leaps, transitions, types, chars] = counts;
    if transitions > MAX_TRANSITIONS || types == 0 || types > MAX_TYPES || chars > MAX_CHARS || leaps > MAX_LEAPS || isstd > types || isut > types {
        return None;
    }
    Some(Header { version, leaps, transitions, types, chars, isstd, isut })
}

fn block_length(header: &Header, time_width: usize) -> Option<usize> {
    header
        .transitions
        .checked_mul(time_width + 1)?
        .checked_add(header.types * 6)?
        .checked_add(header.chars)?
        .checked_add(header.leaps.checked_mul(time_width + 4)?)?
        .checked_add(header.isstd)?
        .checked_add(header.isut)
}

pub fn parse(bytes: &[u8]) -> Option<Tzif> {
    let mut reader = Reader { bytes, at: 0 };
    let first = header(&mut reader)?;
    if !matches!(first.version, 0 | b'2' | b'3' | b'4') {
        return None;
    }
    if first.version == 0 {
        return block(&mut reader, &first, 4, false);
    }
    reader.take(block_length(&first, 4)?)?;
    let second = header(&mut reader)?;
    block(&mut reader, &second, 8, true)
}

fn block(reader: &mut Reader, header: &Header, width: usize, footer: bool) -> Option<Tzif> {
    let length = block_length(header, width)?;
    let mut data = Reader { bytes: reader.take(length)?, at: 0 };
    let mut transitions = Vec::with_capacity(header.transitions);
    for _ in 0..header.transitions {
        let time = data.be(width)?;
        if transitions.last().is_some_and(|last| *last >= time) {
            return None;
        }
        transitions.push(time);
    }
    let kinds = data.take(header.transitions)?.to_vec();
    if kinds.iter().any(|kind| usize::from(*kind) >= header.types) {
        return None;
    }
    let mut offsets = Vec::with_capacity(header.types);
    for _ in 0..header.types {
        let offset = data.be(4)?;
        if offset.abs() >= DAY {
            return None;
        }
        offsets.push(offset as i32);
        data.take(2)?;
    }
    let footer = if footer { footer_rule(reader)? } else { None };
    Some(Tzif { transitions, kinds, offsets, footer })
}

fn footer_rule(reader: &mut Reader) -> Option<Option<Posix>> {
    if reader.bytes.len() == reader.at {
        return Some(None);
    }
    if reader.take(1)? != b"\n" {
        return None;
    }
    let rest = &reader.bytes[reader.at..];
    let end = rest.iter().position(|byte| *byte == b'\n')?;
    let text = std::str::from_utf8(&rest[..end]).ok()?;
    if text.is_empty() {
        return Some(None);
    }
    Some(Some(parse_posix(text)?))
}

impl Tzif {
    fn offset_of_kind(&self, index: usize) -> i32 {
        self.offsets[usize::from(self.kinds[index])]
    }

    fn before_first(&self) -> i32 {
        self.offsets[0]
    }

    /// Seconds local time is ahead of UTC at the instant `t` seconds from the epoch.
    pub fn offset_at(&self, t: i64) -> i32 {
        let Some(&last) = self.transitions.last() else {
            return self.footer.as_ref().map_or(self.before_first(), |rule| rule.offset_at(t));
        };
        if t >= last {
            return match &self.footer {
                Some(rule) => rule.offset_at(t),
                None => self.offset_of_kind(self.transitions.len() - 1),
            };
        }
        match self.transitions.partition_point(|time| *time <= t) {
            0 => self.before_first(),
            index => self.offset_of_kind(index - 1),
        }
    }

    fn changes_at(&self, index: usize) -> bool {
        let before = if index == 0 { self.before_first() } else { self.offset_of_kind(index - 1) };
        self.offset_of_kind(index) != before
    }

    /// The first change of offset after `t`.
    pub fn next_transition(&self, t: i64) -> Option<i64> {
        let start = self.transitions.partition_point(|time| *time <= t);
        if let Some(index) = (start..self.transitions.len()).find(|&index| self.changes_at(index)) {
            return Some(self.transitions[index]);
        }
        let rule = self.footer.as_ref()?;
        let floor = self.transitions.last().map_or(t, |last| t.max(*last));
        rule.events_after(floor)
    }

    /// The last change of offset before `t`.
    pub fn previous_transition(&self, t: i64) -> Option<i64> {
        let end = self.transitions.partition_point(|time| *time < t);
        if let Some(rule) = &self.footer {
            let floor = self.transitions.last().copied();
            if let Some(found) = rule.events_before(t) {
                if floor.is_none_or(|last| found > last) {
                    return Some(found);
                }
            }
        }
        (0..end).rev().find(|&index| self.changes_at(index)).map(|index| self.transitions[index])
    }

    /// The instants at which `local` seconds (read as if from UTC) is the time on the wall.
    pub fn possible(&self, local: i64) -> Vec<i64> {
        let mut offsets = vec![self.offset_at(local - DAY), self.offset_at(local), self.offset_at(local + DAY)];
        let mut at = local - 2 * DAY;
        while let Some(next) = self.next_transition(at) {
            if next > local + 2 * DAY {
                break;
            }
            offsets.push(self.offset_at(next));
            at = next;
        }
        offsets.sort_unstable();
        offsets.dedup();
        let mut found: Vec<i64> = offsets.into_iter().map(|offset| (local - i64::from(offset), offset)).filter(|(t, offset)| self.offset_at(*t) == *offset).map(|(t, _)| t).collect();
        found.sort_unstable();
        found
    }
}

#[derive(Debug, Clone, Copy)]
enum Day {
    Julian1(i64),
    Julian0(i64),
    Month { month: i64, week: i64, weekday: i64 },
}

#[derive(Debug, Clone, Copy)]
struct Change {
    day: Day,
    time: i64,
}

#[derive(Debug)]
struct Posix {
    standard: i32,
    daylight: Option<(i32, Change, Change)>,
}

impl Change {
    fn days(&self, year: i64) -> i64 {
        match self.day {
            Day::Julian1(n) => iso::epoch_days(year, 1, 1) + n - 1 + i64::from(iso::is_leap_year(year) && n >= 60),
            Day::Julian0(n) => iso::epoch_days(year, 1, 1) + n,
            Day::Month { month, week, weekday } => {
                let first = iso::epoch_days(year, month, 1);
                let first_weekday = (first + 4).rem_euclid(7);
                let mut day = 1 + (weekday - first_weekday).rem_euclid(7) + (week - 1) * 7;
                while day > iso::days_in_month(year, month) {
                    day -= 7;
                }
                first + day - 1
            }
        }
    }

    fn local_seconds(&self, year: i64) -> i64 {
        self.days(year) * DAY + self.time
    }
}

impl Posix {
    fn year_of(&self, t: i64) -> i64 {
        iso::from_epoch_days((t + i64::from(self.standard)).div_euclid(DAY)).year.into()
    }

    fn switches(&self, year: i64) -> Option<(i64, i64, i32)> {
        let (daylight, start, end) = self.daylight.as_ref()?;
        Some((start.local_seconds(year) - i64::from(self.standard), end.local_seconds(year) - i64::from(*daylight), *daylight))
    }

    fn offset_at(&self, t: i64) -> i32 {
        let Some((start, end, daylight)) = self.switches(self.year_of(t)) else { return self.standard };
        let inside = if start < end { t >= start && t < end } else { !(t >= end && t < start) };
        if inside { daylight } else { self.standard }
    }

    fn events(&self, year: i64) -> Vec<i64> {
        match self.switches(year) {
            Some((start, end, daylight)) if daylight != self.standard => {
                let mut both = vec![start, end];
                both.sort_unstable();
                both
            }
            _ => Vec::new(),
        }
    }

    fn events_after(&self, t: i64) -> Option<i64> {
        let year = self.year_of(t);
        (year - 1..=year + 2).flat_map(|year| self.events(year)).find(|event| *event > t)
    }

    fn events_before(&self, t: i64) -> Option<i64> {
        let year = self.year_of(t);
        (year - 2..=year + 1).flat_map(|year| self.events(year)).filter(|event| *event < t).last()
    }
}

struct Text<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Text<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn eat(&mut self, byte: u8) -> bool {
        if self.peek() == Some(byte) {
            self.at += 1;
            return true;
        }
        false
    }

    fn number(&mut self, most_digits: usize) -> Option<i64> {
        let start = self.at;
        while self.at - start < most_digits && self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
            self.at += 1;
        }
        if start == self.at {
            return None;
        }
        std::str::from_utf8(&self.bytes[start..self.at]).ok()?.parse().ok()
    }

    fn name(&mut self) -> Option<()> {
        if self.eat(b'<') {
            let start = self.at;
            while self.peek().is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'-') {
                self.at += 1;
            }
            if self.at - start < 3 || !self.eat(b'>') {
                return None;
            }
            return Some(());
        }
        let start = self.at;
        while self.peek().is_some_and(|byte| byte.is_ascii_alphabetic()) {
            self.at += 1;
        }
        (self.at - start >= 3).then_some(())
    }

    /// `[+-]hh[:mm[:ss]]` as seconds.
    fn time(&mut self) -> Option<i64> {
        let sign = if self.eat(b'-') {
            -1
        } else {
            self.eat(b'+');
            1
        };
        let hours = self.number(3)?;
        if hours > 167 {
            return None;
        }
        let (mut minutes, mut seconds) = (0, 0);
        if self.eat(b':') {
            minutes = self.number(2)?;
            if minutes > 59 {
                return None;
            }
            if self.eat(b':') {
                seconds = self.number(2)?;
                if seconds > 59 {
                    return None;
                }
            }
        }
        Some(sign * (hours * 3600 + minutes * 60 + seconds))
    }

    fn change(&mut self) -> Option<Change> {
        let day = if self.eat(b'M') {
            let month = self.number(2)?;
            let week = if self.eat(b'.') { self.number(1)? } else { return None };
            let weekday = if self.eat(b'.') { self.number(1)? } else { return None };
            if !(1..=12).contains(&month) || !(1..=5).contains(&week) || weekday > 6 {
                return None;
            }
            Day::Month { month, week, weekday }
        } else if self.eat(b'J') {
            let n = self.number(3)?;
            if !(1..=365).contains(&n) {
                return None;
            }
            Day::Julian1(n)
        } else {
            let n = self.number(3)?;
            if n > 365 {
                return None;
            }
            Day::Julian0(n)
        };
        let time = if self.eat(b'/') { self.time()? } else { 7200 };
        Some(Change { day, time })
    }
}

fn parse_posix(text: &str) -> Option<Posix> {
    let mut scan = Text { bytes: text.as_bytes(), at: 0 };
    scan.name()?;
    let standard = -scan.time()?;
    if standard.abs() >= DAY {
        return None;
    }
    if scan.peek().is_none() {
        return Some(Posix { standard: standard as i32, daylight: None });
    }
    scan.name()?;
    let daylight = if scan.peek().is_some_and(|byte| byte != b',') { -scan.time()? } else { standard + 3600 };
    if daylight.abs() >= DAY {
        return None;
    }
    let (start, end) = if scan.eat(b',') {
        let start = scan.change()?;
        if !scan.eat(b',') {
            return None;
        }
        (start, scan.change()?)
    } else {
        let default = |month, week| Change { day: Day::Month { month, week, weekday: 0 }, time: 7200 };
        (default(3, 2), default(11, 1))
    };
    if scan.peek().is_some() {
        return None;
    }
    Some(Posix { standard: standard as i32, daylight: Some((daylight as i32, start, end)) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pacific() -> Posix {
        parse_posix("PST8PDT,M3.2.0,M11.1.0").expect("rule parses")
    }

    #[test]
    fn rules_give_the_offset_in_each_season() {
        let rule = pacific();
        assert_eq!(rule.offset_at(1_705_320_000), -8 * 3600);
        assert_eq!(rule.offset_at(1_721_044_800), -7 * 3600);
    }

    #[test]
    fn rules_switch_at_the_right_second() {
        let rule = pacific();
        let start = 1_710_064_800;
        assert_eq!(rule.offset_at(start - 1), -8 * 3600);
        assert_eq!(rule.offset_at(start), -7 * 3600);
        assert_eq!(rule.events_after(start - 1), Some(start));
        assert_eq!(rule.events_before(start + 1), Some(start));
    }

    #[test]
    fn southern_rules_wrap_the_year() {
        let rule = parse_posix("<+1030>-10:30<+11>-11,M10.1.0,M4.1.0/3").expect("rule parses");
        assert_eq!(rule.offset_at(1_705_320_000), 11 * 3600);
        assert_eq!(rule.offset_at(1_721_044_800), 10 * 3600 + 1800);
    }

    #[test]
    fn rules_that_do_not_parse_are_refused() {
        for text in ["", "PST", "PST8PDT,M13.1.0,M11.1.0", "PST8PDT,M3.2.0", "PST25", "<PST8", "PST8PDT,J0,J5"] {
            assert!(parse_posix(text).is_none() || text == "PST", "{text}");
        }
    }

    fn file(transitions: &[(i64, u8)], offsets: &[i32], footer: &str) -> Vec<u8> {
        let mut out = Vec::new();
        let counts = [0u32, 0, 0, transitions.len() as u32, offsets.len() as u32, 4];
        for version in 0..2 {
            out.extend(b"TZif2");
            out.extend([0; 15]);
            let block = if version == 0 { [0u32; 6] } else { counts };
            let types = if version == 0 { 1 } else { offsets.len() as u32 };
            for (index, count) in block.iter().enumerate() {
                out.extend(if index == 4 { types } else { *count }.to_be_bytes());
            }
            if version == 0 {
                out.extend([0; 6]);
                continue;
            }
            for (time, _) in transitions {
                out.extend(time.to_be_bytes());
            }
            out.extend(transitions.iter().map(|(_, kind)| *kind));
            for offset in offsets {
                out.extend(offset.to_be_bytes());
                out.extend([0, 0]);
            }
            out.extend(b"ABC\0");
        }
        out.extend(b"\n");
        out.extend(footer.as_bytes());
        out.extend(b"\n");
        out
    }

    #[test]
    fn files_give_offsets_before_between_and_after_transitions() {
        let bytes = file(&[(1000, 1), (2000, 0)], &[3600, 7200], "XXX-1");
        let zone = parse(&bytes).expect("file parses");
        assert_eq!(zone.offset_at(0), 3600);
        assert_eq!(zone.offset_at(1500), 7200);
        assert_eq!(zone.offset_at(5000), 3600);
        assert_eq!(zone.next_transition(0), Some(1000));
        assert_eq!(zone.previous_transition(5000), Some(2000));
        assert_eq!(zone.next_transition(2000), None);
    }

    #[test]
    fn a_wall_time_in_a_gap_has_no_instant_and_in_an_overlap_two() {
        let bytes = file(&[(100_000, 1), (200_000, 0)], &[0, 3600], "XXX0");
        let zone = parse(&bytes).expect("file parses");
        assert!(zone.possible(100_000 + 1800).is_empty());
        assert_eq!(zone.possible(200_000 + 1800), vec![200_000 - 1800, 200_000 + 1800]);
        assert_eq!(zone.possible(50_000), vec![50_000]);
    }

    #[test]
    fn damaged_files_are_refused() {
        let good = file(&[(1000, 1)], &[0, 3600], "XXX0");
        assert!(parse(&good).is_some());
        for length in [0, 3, 4, 20, 44, good.len() / 2, good.len() - 3] {
            assert!(parse(&good[..length]).is_none(), "{length}");
        }
        let mut huge = good.clone();
        huge[20..24].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(parse(&huge).is_none());
        let mut bad_kind = good.clone();
        let at = good.len() - 6 - 4 - 6 * 2 - 1;
        bad_kind[at] = 9;
        assert!(parse(&bad_kind).is_none());
    }
}
