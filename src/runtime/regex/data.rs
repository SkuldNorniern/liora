//! Unicode 17.0 data for regular expressions, read from `unicode.bin` as it is needed.
//!
//! The file holds every range set once, as varint deltas, whatever properties share it; the
//! names of the properties and what they are called by; the classes of characters that match
//! when case does not matter; and the emoji sequences. Nothing is unpacked before a pattern
//! uses it. `gen-regex-unicode.js` in the tools directory makes it.
use super::set::Ranges;
use std::sync::OnceLock;

static DATA: &[u8] = include_bytes!("unicode.bin");

const INDEX: usize = 0;
const SETS: usize = 1;
const NAMES: usize = 2;
const FOLDS: usize = 3;
const SEQUENCES: usize = 4;

fn part(index: usize) -> &'static [u8] {
    let word = |at: usize| u32::from_le_bytes([DATA[at], DATA[at + 1], DATA[at + 2], DATA[at + 3]]) as usize;
    let count = word(0);
    let start = word(4 + index * 4);
    let end = if index + 1 < count { word(8 + index * 4) } else { DATA.len() };
    &DATA[start..end]
}

fn varint(bytes: &mut &[u8]) -> u32 {
    let (mut value, mut shift) = (0u64, 0);
    loop {
        let byte = bytes[0];
        *bytes = &bytes[1..];
        value |= u64::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return value as u32;
        }
        shift += 7;
    }
}

fn set_offsets() -> &'static Vec<usize> {
    static OFFSETS: OnceLock<Vec<usize>> = OnceLock::new();
    OFFSETS.get_or_init(|| {
        let mut rest = part(INDEX);
        let count = varint(&mut rest) as usize;
        (0..count).map(|_| varint(&mut rest) as usize).collect()
    })
}

fn decode_set(index: usize) -> Ranges {
    let mut bytes = &part(SETS)[set_offsets()[index]..];
    let count = varint(&mut bytes);
    let mut previous = 0;
    (0..count)
        .map(|_| {
            let from = previous + varint(&mut bytes);
            let to = from + varint(&mut bytes);
            previous = to;
            (from, to)
        })
        .collect()
}

fn names() -> &'static str {
    std::str::from_utf8(part(NAMES)).unwrap_or_default()
}

/// What `\p{name}` and `\p{name=value}` stand for, when the name is one.
pub fn property(name: &str, value: Option<&str>) -> Option<Ranges> {
    match value {
        None => lookup("gb", name, false),
        Some(value) => match name {
            "General_Category" | "gc" => lookup("g", value, false),
            "Script" | "sc" => lookup("s", value, false),
            "Script_Extensions" | "scx" => lookup("s", value, true),
            _ => None,
        },
    }
}

fn lookup(kinds: &str, wanted: &str, extensions: bool) -> Option<Ranges> {
    for line in names().lines() {
        let mut fields = line.split('\t');
        let kind = fields.next()?;
        if !kinds.contains(kind) {
            continue;
        }
        let set: usize = fields.next()?.parse().ok()?;
        let set = if kind == "s" {
            let with_extensions: usize = fields.next()?.parse().ok()?;
            if extensions { with_extensions } else { set }
        } else {
            set
        };
        if fields.any(|alias| alias == wanted) {
            return Some(decode_set(set));
        }
    }
    None
}

/// The properties of strings.
pub const STRING_PROPERTIES: [&str; 7] = [
    "Basic_Emoji",
    "Emoji_Keycap_Sequence",
    "RGI_Emoji_Modifier_Sequence",
    "RGI_Emoji_Flag_Sequence",
    "RGI_Emoji_Tag_Sequence",
    "RGI_Emoji_ZWJ_Sequence",
    "RGI_Emoji",
];

/// The code points and the longer sequences a property of strings holds, or `None`.
pub fn string_property(name: &str) -> Option<(Ranges, Vec<Vec<u32>>)> {
    let which = STRING_PROPERTIES.iter().position(|known| *known == name)?;
    static LISTS: OnceLock<(usize, Vec<Vec<Vec<u32>>>)> = OnceLock::new();
    let (singles, lists) = LISTS.get_or_init(|| {
        let mut bytes = part(SEQUENCES);
        let singles = varint(&mut bytes) as usize;
        let lists = (0..6)
            .map(|_| {
                let count = varint(&mut bytes);
                (0..count)
                    .map(|_| {
                        let length = varint(&mut bytes);
                        (0..length).map(|_| varint(&mut bytes)).collect()
                    })
                    .collect()
            })
            .collect();
        (singles, lists)
    });
    if which == 0 {
        return Some((decode_set(*singles), lists[0].clone()));
    }
    if which == 6 {
        return Some((decode_set(*singles), lists.iter().flatten().cloned().collect()));
    }
    Some((Ranges::new(), lists[which].clone()))
}

/// Characters that match each other when case does not matter.
pub struct Folds {
    unicode: Vec<Class>,
    legacy: Vec<Class>,
}

struct Class {
    /// The character all of them are compared as.
    canonical: u32,
    members: Vec<u32>,
}

impl Folds {
    pub fn classes(&self, unicode: bool) -> impl Iterator<Item = &[u32]> {
        (if unicode { &self.unicode } else { &self.legacy }).iter().map(|class| class.members.as_slice())
    }

    /// What `c` is compared as: simple case folding with `u` and `v`, the uppercase letter without.
    pub fn canonical(&self, c: u32, unicode: bool) -> u32 {
        if c < 0x80 {
            return if (0x61..0x7B).contains(&c) { c - 0x20 } else { c };
        }
        let which = usize::from(!unicode);
        let pairs = CANONICALS[which].get_or_init(|| {
            let classes = if unicode { &self.unicode } else { &self.legacy };
            let mut pairs: Vec<(u32, u32)> = classes.iter().flat_map(|class| class.members.iter().map(|&member| (member, class.canonical))).collect();
            pairs.sort_unstable();
            pairs
        });
        pairs.binary_search_by_key(&c, |&(member, _)| member).map_or(c, |at| pairs[at].1)
    }
}

static CANONICALS: [OnceLock<Vec<(u32, u32)>>; 2] = [OnceLock::new(), OnceLock::new()];

pub fn folds() -> &'static Folds {
    static FOLDS_TABLE: OnceLock<Folds> = OnceLock::new();
    FOLDS_TABLE.get_or_init(|| {
        let mut bytes = part(FOLDS);
        let mut read = |with_canonical: bool| {
            let count = varint(&mut bytes);
            let mut previous = 0;
            (0..count)
                .map(|_| {
                    let size = varint(&mut bytes);
                    let canonical = if with_canonical { Some(varint(&mut bytes)) } else { None };
                    previous += varint(&mut bytes);
                    let mut members = vec![previous];
                    for _ in 1..size {
                        let next = members[members.len() - 1] + varint(&mut bytes);
                        members.push(next);
                    }
                    Class { canonical: canonical.unwrap_or(members[0]), members }
                })
                .collect::<Vec<_>>()
        };
        let unicode = read(false);
        let legacy = read(true);
        Folds { unicode, legacy }
    })
}
