//! Time zones: offsets, `UTC`, and the named zones of the system's zoneinfo directory.
//!
//! A named zone is read on first use from the TZif file the name leads to and kept for the life of
//! the thread. A name from script is checked against a strict grammar and then against the names
//! `tzdata.zi` lists, or the directory's own entries, so it never becomes a path of its own making.
use std::cell::RefCell;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use super::arith::NS_PER_SECOND;
use super::cx::{R, Throw, range, type_error};
use super::parse::{self, Goal};
use super::tzif::{self, Tzif};
use crate::fast_hash::HashMap;
use super::{Record, record};
use crate::runtime::{Heap, Value};

const MAX_FILE: u64 = 1 << 20;
const MAX_INDEX: u64 = 8 << 20;
const MAX_NAME: usize = 100;
const MINUTE_NS: i64 = 60_000_000_000;

#[derive(Clone, Copy, Debug)]
pub enum TimeZone {
    Offset(i64),
    Named(u32),
}

enum Data {
    Fixed(i32),
    Rules(Rc<Tzif>),
    #[cfg_attr(not(windows), allow(dead_code))]
    Host,
}

struct Entry {
    id: String,
    primary: u32,
    data: Data,
}

#[derive(Default)]
struct Registry {
    entries: Vec<Entry>,
    by_key: HashMap<String, u32>,
    index: Option<Option<HashMap<String, (String, Option<String>)>>>,
    dir: Option<Option<PathBuf>>,
}

thread_local! {
    static REGISTRY: RefCell<Registry> = RefCell::new(Registry::default());
}

const UTC_NAMES: [&str; 4] = ["UTC", "Etc/UTC", "Etc/GMT", "GMT"];

/// Whether `name` is made of the parts a time zone identifier may have.
pub fn name_is_well_formed(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && name.split('/').all(|part| {
            let bytes = part.as_bytes();
            (1..=14).contains(&bytes.len())
                && (bytes[0].is_ascii_alphabetic() || bytes[0] == b'.' || bytes[0] == b'_')
                && bytes.iter().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'+'))
                && part != "."
                && part != ".."
        })
}

fn zoneinfo_dir() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(dir) = std::env::var_os("TZDIR").filter(|dir| !dir.is_empty()) {
        candidates.push(PathBuf::from(dir));
    } else {
        candidates.extend(["/usr/share/zoneinfo", "/usr/lib/zoneinfo", "/usr/share/lib/zoneinfo", "/etc/zoneinfo"].map(PathBuf::from));
    }
    candidates.into_iter().find_map(|dir| fs::canonicalize(dir).ok().filter(|dir| dir.is_dir()))
}

fn read_limited(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path).ok()?.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

fn read_index(dir: &Path) -> Option<HashMap<String, (String, Option<String>)>> {
    let bytes = read_limited(&dir.join("tzdata.zi"), MAX_INDEX)?;
    let text = String::from_utf8(bytes).ok()?;
    let mut names: HashMap<String, (String, Option<String>)> = HashMap::default();
    for line in text.lines() {
        let mut words = line.split(' ');
        match words.next() {
            Some("Z") => {
                if let Some(name) = words.next().filter(|name| name_is_well_formed(name) && *name != "Factory") {
                    names.insert(name.to_ascii_lowercase(), (name.to_string(), None));
                }
            }
            Some("L") => {
                if let (Some(target), Some(link)) = (words.next(), words.next())
                    && name_is_well_formed(target)
                    && name_is_well_formed(link)
                {
                    names.insert(link.to_ascii_lowercase(), (link.to_string(), Some(target.to_string())));
                }
            }
            _ => {}
        }
    }
    // A zone that stands for a country of its own is primary, whatever it shares its rules with.
    let countries = read_limited(&dir.join("zone.tab"), MAX_INDEX).unwrap_or_default();
    for line in String::from_utf8_lossy(&countries).lines().filter(|line| !line.starts_with('#')) {
        if let Some((_, target)) = line.split('\t').nth(2).and_then(|name| names.get_mut(&name.to_ascii_lowercase())) {
            *target = None;
        }
    }
    (!names.is_empty()).then_some(names)
}

/// The file below `dir` that holds the zone `name`, which must be a name the directory lists.
fn read_zone(dir: &Path, name: &str) -> Option<Tzif> {
    if !name_is_well_formed(name) {
        return None;
    }
    let path = fs::canonicalize(dir.join(name)).ok()?;
    if !path.starts_with(dir) {
        return None;
    }
    tzif::parse(&read_limited(&path, MAX_FILE)?)
}

/// The entries of `dir` that match `name` ignoring case, one path part at a time.
fn walk_directory(dir: &Path, name: &str) -> Option<(String, Option<String>)> {
    let mut found = PathBuf::new();
    let mut spelled = Vec::new();
    for part in name.split('/') {
        if part.contains('.') || matches!(part.to_ascii_lowercase().as_str(), "posix" | "right" | "localtime" | "posixrules" | "factory") {
            return None;
        }
        let entry = fs::read_dir(dir.join(&found)).ok()?.flatten().find(|entry| entry.file_name().to_str().is_some_and(|candidate| candidate.eq_ignore_ascii_case(part)))?;
        let exact = entry.file_name().into_string().ok()?;
        found.push(&exact);
        spelled.push(exact);
    }
    let real = fs::canonicalize(dir.join(&found)).ok()?;
    let relative = real.strip_prefix(dir).ok()?.to_str()?.to_string();
    let spelled = spelled.join("/");
    let target = (relative != spelled && name_is_well_formed(&relative)).then_some(relative);
    Some((spelled, target))
}

impl Registry {
    fn add(&mut self, id: &str, primary: Option<u32>, data: Data) -> u32 {
        let index = self.entries.len() as u32;
        self.entries.push(Entry { id: id.to_string(), primary: primary.unwrap_or(index), data });
        self.by_key.insert(id.to_ascii_lowercase(), index);
        index
    }

    fn seed(&mut self) {
        if !self.entries.is_empty() {
            return;
        }
        let utc = self.add("UTC", None, Data::Fixed(0));
        for name in &UTC_NAMES[1..] {
            self.add(name, Some(utc), Data::Fixed(0));
        }
    }

    fn zoneinfo(&mut self) -> Option<PathBuf> {
        self.dir.get_or_insert_with(zoneinfo_dir).clone()
    }

    fn names(&mut self) -> Option<&HashMap<String, (String, Option<String>)>> {
        if self.index.is_none() {
            let dir = self.zoneinfo();
            self.index = Some(dir.and_then(|dir| read_index(&dir)));
        }
        self.index.as_ref()?.as_ref()
    }

    fn resolve(&mut self, key: &str, name: &str) -> Option<(String, Option<String>)> {
        if let Some(names) = self.names() {
            return names.get(key).cloned();
        }
        let dir = self.zoneinfo()?;
        walk_directory(&dir, name)
    }

    fn lookup(&mut self, name: &str) -> Option<u32> {
        self.seed();
        let key = name.to_ascii_lowercase();
        if let Some(index) = self.by_key.get(&key) {
            return Some(*index);
        }
        let Some((canonical, target)) = self.resolve(&key, name) else { return self.host(name) };
        let primary = match &target {
            Some(target) => Some(self.lookup(target)?),
            None => None,
        };
        let data = self.load(&canonical, target.as_deref())?;
        let index = self.add(&canonical, primary, data);
        Some(index)
    }

    fn load(&mut self, canonical: &str, target: Option<&str>) -> Option<Data> {
        let dir = self.zoneinfo()?;
        let rules = read_zone(&dir, canonical).or_else(|| target.and_then(|target| read_zone(&dir, target)))?;
        Some(Data::Rules(Rc::new(rules)))
    }

    #[cfg(windows)]
    fn host(&mut self, name: &str) -> Option<u32> {
        let (id, target) = crate::runtime::zone::spelling(name)?;
        crate::runtime::zone::offset_ms(id, 0.0)?;
        let primary = match target {
            Some(target) => Some(self.lookup(target)?),
            None => None,
        };
        Some(self.add(id, primary, Data::Host))
    }

    #[cfg(not(windows))]
    fn host(&mut self, _: &str) -> Option<u32> {
        None
    }
}

fn with_entry<T>(index: u32, f: impl FnOnce(&Entry) -> T) -> T {
    REGISTRY.with(|registry| {
        if registry.borrow().entries.is_empty() {
            registry.borrow_mut().seed();
        }
        f(&registry.borrow().entries[index as usize])
    })
}

fn local_seconds(ns: i128) -> i64 {
    ns.div_euclid(NS_PER_SECOND) as i64
}

fn host_offset(id: &str, seconds: i64) -> i32 {
    crate::runtime::zone::offset_ms(id, seconds as f64 * 1000.0).map_or(0, |ms| (ms / 1000.0) as i32)
}

fn host_transition(id: &str, from: i64, forward: bool) -> Option<i64> {
    let step = if forward { 6 * 3600 } else { -6 * 3600 };
    let start = host_offset(id, from);
    let mut near = from;
    for _ in 0..(366 * 4 * 2) {
        let far = near + step;
        if host_offset(id, far) != start {
            let (mut inside, mut outside) = (near, far);
            while (inside - outside).abs() > 1 {
                let middle = inside + (outside - inside) / 2;
                if host_offset(id, middle) == start {
                    inside = middle;
                } else {
                    outside = middle;
                }
            }
            return Some(if forward { outside } else { inside });
        }
        near = far;
    }
    None
}

impl Data {
    fn offset_at(&self, id: &str, seconds: i64) -> i32 {
        match self {
            Data::Fixed(offset) => *offset,
            Data::Rules(rules) => rules.offset_at(seconds),
            Data::Host => host_offset(id, seconds),
        }
    }
}

impl TimeZone {
    pub const UTC: TimeZone = TimeZone::Named(0);

    /// The offset from UTC, in nanoseconds, at the instant `epoch_ns`.
    pub fn offset_ns_at(&self, epoch_ns: i128) -> i64 {
        match self {
            TimeZone::Offset(minutes) => minutes * MINUTE_NS,
            TimeZone::Named(index) => with_entry(*index, |entry| i64::from(entry.data.offset_at(&entry.id, local_seconds(epoch_ns))) * NS_PER_SECOND as i64),
        }
    }

    /// The instants whose wall clock time reads `local_ns` (counted from the epoch as if in UTC).
    pub fn possible_instants(&self, local_ns: i128) -> Vec<i128> {
        match self {
            TimeZone::Offset(minutes) => vec![local_ns - i128::from(minutes * MINUTE_NS)],
            TimeZone::Named(index) => with_entry(*index, |entry| {
                let seconds = local_seconds(local_ns);
                let rest = local_ns - i128::from(seconds) * NS_PER_SECOND;
                let found = match &entry.data {
                    Data::Fixed(offset) => vec![seconds - i64::from(*offset)],
                    Data::Rules(rules) => rules.possible(seconds),
                    Data::Host => {
                        let mut found: Vec<i64> = [-1i64, 0, 1].iter().map(|day| host_offset(&entry.id, seconds + day * 86_400)).collect::<std::collections::BTreeSet<_>>().into_iter().map(|offset| seconds - i64::from(offset)).filter(|instant| i64::from(host_offset(&entry.id, *instant)) == seconds - instant).collect();
                        found.sort_unstable();
                        found
                    }
                };
                found.into_iter().map(|instant| i128::from(instant) * NS_PER_SECOND + rest).collect()
            }),
        }
    }

    /// The first instant after `epoch_ns` at which the offset changes.
    pub fn next_transition(&self, epoch_ns: i128) -> Option<i128> {
        let TimeZone::Named(index) = self else { return None };
        let found = with_entry(*index, |entry| match &entry.data {
            Data::Fixed(_) => None,
            Data::Rules(rules) => rules.next_transition(local_seconds(epoch_ns)),
            Data::Host => host_transition(&entry.id, local_seconds(epoch_ns), true),
        })?;
        Some(i128::from(found) * NS_PER_SECOND)
    }

    /// The last instant before `epoch_ns` at which the offset changed.
    pub fn previous_transition(&self, epoch_ns: i128) -> Option<i128> {
        let TimeZone::Named(index) = self else { return None };
        let ceiling = -(-epoch_ns).div_euclid(NS_PER_SECOND) as i64;
        let found = with_entry(*index, |entry| match &entry.data {
            Data::Fixed(_) => None,
            Data::Rules(rules) => rules.previous_transition(ceiling),
            Data::Host => host_transition(&entry.id, ceiling - 1, false),
        })?;
        Some(i128::from(found) * NS_PER_SECOND)
    }

    /// `timeZoneId`: the identifier as it was given, in the case the database spells it.
    pub fn primary_id(&self) -> String {
        match self {
            TimeZone::Offset(_) => self.id(),
            TimeZone::Named(index) => {
                let primary = with_entry(*index, |entry| entry.primary);
                with_entry(primary, |entry| entry.id.clone())
            }
        }
    }

    pub fn id(&self) -> String {
        match self {
            TimeZone::Offset(minutes) => super::format::offset_text(minutes * MINUTE_NS, true),
            TimeZone::Named(index) => with_entry(*index, |entry| entry.id.clone()),
        }
    }
}

impl PartialEq for TimeZone {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (TimeZone::Offset(one), TimeZone::Offset(two)) => one == two,
            (TimeZone::Named(one), TimeZone::Named(two)) => with_entry(*one, |one| with_entry(*two, |two| one.primary == two.primary)),
            _ => false,
        }
    }
}

impl Eq for TimeZone {}

/// An identifier: `±HH:MM` or the name of a zone, ignoring case.
pub fn parse_identifier(text: &str) -> R<TimeZone> {
    if matches!(text.as_bytes().first(), Some(b'+' | b'-')) {
        return match parse::parse_offset_minutes(text) {
            Some(minutes) => Ok(TimeZone::Offset(minutes)),
            None => range("invalid time zone offset"),
        };
    }
    if !name_is_well_formed(text) {
        return range("invalid time zone identifier");
    }
    match REGISTRY.with(|registry| registry.borrow_mut().lookup(text)) {
        Some(index) => Ok(TimeZone::Named(index)),
        None => range("unknown time zone"),
    }
}

/// `ToTemporalTimeZoneIdentifier` for a string.
pub fn to_time_zone_identifier(heap: &Heap, value: &Value) -> R<TimeZone> {
    if let Some(Record::Zoned(_, zone, _)) = record(heap, value) {
        return Ok(zone);
    }
    let Value::String(text) = value else { return type_error("time zone must be a string") };
    let text = text.as_str();
    if let Ok(zone) = parse_identifier(text) {
        return Ok(zone);
    }
    if let Ok(parsed) = parse::parse_iso_date_time(text, Goal::TimeZone) {
        if let Some(name) = parsed.time_zone {
            return parse_identifier(&name);
        }
        if parsed.utc {
            return Ok(TimeZone::UTC);
        }
        if let Some(ns) = parsed.offset_ns {
            return Ok(TimeZone::Offset(ns / MINUTE_NS));
        }
    }
    Err(Throw::Range("invalid time zone".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_with_a_path_of_their_own_are_not_identifiers() {
        for name in ["", "..", "../etc/passwd", "/etc/passwd", "a//b", "America/../UTC", "a/.", "A\0B", "Europe/\u{e9}", "x".repeat(200).as_str(), "ThisPartIsWayTooLong/B"] {
            assert!(!name_is_well_formed(name), "{name:?}");
        }
        assert!(name_is_well_formed("America/Argentina/ComodRivadavia"));
        assert!(name_is_well_formed("Etc/GMT+5"));
    }

    #[test]
    fn utc_and_offsets_need_no_files() {
        let utc = parse_identifier("uTc").expect("UTC");
        assert_eq!(utc.id(), "UTC");
        assert_eq!(utc.offset_ns_at(0), 0);
        assert_eq!(parse_identifier("etc/gmt").expect("Etc/GMT").id(), "Etc/GMT");
        assert!(parse_identifier("etc/gmt").expect("Etc/GMT") == utc);
        let offset = parse_identifier("-05:30").expect("offset");
        assert_eq!(offset.id(), "-05:30");
        assert_eq!(offset.offset_ns_at(0), -(5 * 60 + 30) * MINUTE_NS);
        assert_eq!(offset.possible_instants(0), vec![(5 * 60 + 30) * i128::from(MINUTE_NS)]);
        assert!(offset != utc);
    }

    #[test]
    fn unknown_zones_are_range_errors() {
        for name in ["Nowhere/Town", "localtime", "posixrules", "Factory", "tzdata.zi", "America", "../UTC"] {
            assert!(matches!(parse_identifier(name), Err(Throw::Range(_))), "{name}");
        }
    }

    #[test]
    fn a_named_zone_follows_its_rules() {
        let Ok(zone) = parse_identifier("america/new_york") else { return };
        assert_eq!(zone.id(), "America/New_York");
        let hours = |epoch_s: i128| zone.offset_ns_at(epoch_s * NS_PER_SECOND) / 3_600_000_000_000;
        assert_eq!((hours(1_705_320_000), hours(1_721_044_800)), (-5, -4));
        let spring = 1_710_054_000 * NS_PER_SECOND;
        assert_eq!(zone.next_transition(spring - 1), Some(spring));
        assert_eq!(zone.previous_transition(spring + 1), Some(spring));
        assert_eq!(zone.previous_transition(spring), Some(1_699_164_000 * NS_PER_SECOND));
        let wall = |days: i128, seconds: i128| (days * 86_400 + seconds) * NS_PER_SECOND;
        assert!(zone.possible_instants(wall(19_792, 2 * 3600 + 1800)).is_empty());
        assert_eq!(zone.possible_instants(wall(19_792, 3600)), vec![wall(19_792, 3600 + 5 * 3600)]);
    }

    #[test]
    fn an_overlap_gives_two_instants() {
        let Ok(zone) = parse_identifier("America/New_York") else { return };
        let found = zone.possible_instants((20_030 * 86_400 + 5400) * NS_PER_SECOND);
        assert_eq!(found, vec![(1_730_613_600 - 1800) * NS_PER_SECOND, (1_730_613_600 + 1800) * NS_PER_SECOND]);
    }
}
