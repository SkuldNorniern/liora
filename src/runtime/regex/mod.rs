//! ECMAScript regular expressions.
//!
//! A pattern is read into a tree (`parse`), compiled into a small program (`compile`) and run by a
//! backtracking machine with an explicit stack (`exec`), so long texts cannot overflow the native
//! stack. Positions are UTF-16 indices. Without `u` and `v` the machine reads a unit at a time,
//! with them a code point at a time; a text of ASCII is run as its bytes, never widened.
mod compile;
pub mod data;
mod exec;
mod parse;
pub mod set;

use crate::fast_hash::HashMap;
use crate::runtime::js_str::{JsStr, TextBuilder};
use compile::{Compiler, Inst};
use std::cell::RefCell;
use std::rc::Rc;

/// Backtracking steps one match attempt may take before giving up.
const STEP_LIMIT: u64 = 50_000_000;
/// Instructions a compiled pattern may have (bounds `{n,m}` expansion).
const PROGRAM_LIMIT: usize = 200_000;
const UNROLLED_COUNT: u32 = 8;
/// Groups inside each other.
pub const DEEPEST_GROUP: usize = 250;

#[derive(Clone, Copy, Default, Debug)]
pub struct Flags {
    pub global: bool,
    pub ignore_case: bool,
    pub multiline: bool,
    pub dot_all: bool,
    /// `u` or `v`: patterns and texts are read as code points.
    pub unicode: bool,
    pub unicode_sets: bool,
    pub sticky: bool,
    pub has_indices: bool,
}

impl Flags {
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut flags = Self::default();
        for c in text.chars() {
            let slot = match c {
                'g' => &mut flags.global,
                'i' => &mut flags.ignore_case,
                'm' => &mut flags.multiline,
                's' => &mut flags.dot_all,
                'u' => &mut flags.unicode,
                'v' => &mut flags.unicode_sets,
                'y' => &mut flags.sticky,
                'd' => &mut flags.has_indices,
                other => return Err(format!("Invalid regular expression flags '{other}'")),
            };
            if *slot {
                return Err(format!("Duplicate regular expression flag '{c}'"));
            }
            *slot = true;
        }
        if flags.unicode && flags.unicode_sets {
            return Err("Invalid regular expression flags 'uv'".to_string());
        }
        flags.unicode |= flags.unicode_sets;
        Ok(flags)
    }
}

pub fn is_space(c: char) -> bool {
    matches!(c, '\t' | '\u{0B}' | '\u{0C}' | ' ' | '\u{A0}' | '\u{FEFF}' | '\u{1680}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\n' | '\r')
        || ('\u{2000}'..='\u{200A}').contains(&c)
}

/// The characters `\w` stands for: with `u` and `i` together it holds the two that fold into
/// ASCII letters as well.
pub(crate) fn word_set(extended: bool) -> set::Ranges {
    let mut ranges = vec![(0x30, 0x39), (0x41, 0x5A), (0x5F, 0x5F), (0x61, 0x7A)];
    if extended {
        ranges.extend([(0x17F, 0x17F), (0x212A, 0x212A)]);
    }
    ranges
}

/// What `c` is compared as when case does not matter.
pub(crate) fn fold_of(c: u32, unicode: bool) -> u32 {
    data::folds().canonical(c, unicode)
}

/// A compiled regular expression.
#[derive(Debug)]
pub struct Regex {
    program: Vec<Inst>,
    classes: Vec<compile::Matcher>,
    registers: usize,
    /// Capturing groups, not counting the whole match.
    pub groups: usize,
    /// Named groups and their indices, in pattern order.
    pub names: Vec<(String, usize)>,
    pub flags: Flags,
    /// The characters a match can start with, when few and known.
    starts: Option<Box<[(u32, bool)]>>,
    /// The groups that back references name.
    shared: Vec<usize>,
}

/// Capture spans of one match, in UTF-16 indices: index 0 is the whole match.
pub type Captures = Vec<Option<(usize, usize)>>;

/// The text a pattern runs on.
#[derive(Clone, Copy)]
pub enum Subject<'a> {
    Ascii(&'a [u8]),
    Units(&'a [u16]),
}

impl Subject<'_> {
    pub fn len(&self) -> usize {
        match self {
            Subject::Ascii(bytes) => bytes.len(),
            Subject::Units(units) => units.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn unit(&self, at: usize) -> Option<u16> {
        match self {
            Subject::Ascii(bytes) => bytes.get(at).map(|&byte| u16::from(byte)),
            Subject::Units(units) => units.get(at).copied(),
        }
    }
}

/// Every character a match can begin with, and whether it is a folded one, or `None` when a match may begin with anything or
/// with nothing.
fn starting_chars(program: &[Inst], unicode: bool) -> Option<Box<[(u32, bool)]>> {
    let mut seen = vec![false; program.len()];
    let mut pending = vec![0];
    let mut chars: Vec<(u32, bool)> = Vec::new();
    while let Some(pc) = pending.pop() {
        if std::mem::replace(&mut seen[pc], true) {
            continue;
        }
        match &program[pc] {
            Inst::Char { c, back: false } | Inst::Folded { c, back: false } => {
                let folded = matches!(program[pc], Inst::Folded { .. });
                if *c > 0xFFFF || unicode && (0xD800..0xE000).contains(c) {
                    return None;
                }
                if !chars.contains(&(*c, folded)) {
                    chars.push((*c, folded));
                }
                if chars.len() > 8 {
                    return None;
                }
            }
            Inst::Split(first, second) => pending.extend([*second, *first]),
            Inst::Jmp(target) => pending.push(*target),
            Inst::Save(_) | Inst::Mark(_) | Inst::ClearCaptures(..) => pending.push(pc + 1),
            _ => return None,
        }
    }
    Some(chars.into_boxed_slice())
}

impl Regex {
    pub fn new(pattern: &JsStr, flags: &str) -> Result<Self, String> {
        let flags = Flags::parse(flags)?;
        let tree = parse::parse(&source_of(pattern, flags), flags)?;
        let mut compiler = Compiler { flags, shared: Vec::new(), program: Vec::new(), classes: Vec::new(), registers: 0 };
        compiler.compile(&tree.node, &tree.names, false)?;
        compiler.program.push(Inst::Match);
        let starts = starting_chars(&compiler.program, flags.unicode);
        Ok(Self { starts, shared: compiler.shared, program: compiler.program, classes: compiler.classes, registers: compiler.registers, groups: tree.groups, names: tree.names, flags })
    }

    /// The first match starting at or after `start` (exactly at `start`
    /// when sticky), as capture spans.
    pub fn exec_at(&self, text: Subject, start: usize) -> Option<Captures> {
        self.find(text, start, self.flags.sticky)
    }

    /// The first match starting at or after `start`, whatever the sticky flag says.
    pub fn search_from(&self, text: Subject, start: usize) -> Option<Captures> {
        self.find(text, start, false)
    }

    fn find(&self, text: Subject, start: usize, sticky: bool) -> Option<Captures> {
        match text {
            Subject::Ascii(bytes) => exec::find(self, bytes, start, sticky),
            Subject::Units(units) => exec::find(self, units, start, sticky),
        }
    }
}

thread_local! {
    static CACHE: RefCell<HashMap<(JsStr, String), Rc<Regex>>> = RefCell::new(HashMap::default());
}

/// The characters of a pattern: its code points with `u` and `v`, else its units.
fn source_of(pattern: &JsStr, flags: Flags) -> Vec<u32> {
    if flags.unicode { pattern.to_code_points() } else { pattern.to_units().into_iter().map(u32::from).collect() }
}

/// The compiled form of `pattern` with `flags`, shared between uses.
pub fn compile(pattern: &JsStr, flags: &str) -> Result<Rc<Regex>, String> {
    let key = (pattern.clone(), flags.to_string());
    if let Some(found) = CACHE.with(|cache| cache.borrow().get(&key).cloned()) {
        return Ok(found);
    }
    let regex = Rc::new(Regex::new(pattern, flags)?);
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.insert(key, regex.clone());
    });
    Ok(regex)
}

/// Checks a pattern and its flags without keeping what it compiles to.
pub fn check(pattern: &JsStr, flags: &str) -> Result<(), String> {
    let flags = Flags::parse(flags)?;
    parse::parse(&source_of(pattern, flags), flags).map(|_| ())
}

/// The group a name stands for: of those sharing it, the one that took part.
pub fn named_index(names: &[(String, usize)], name: &str, captures: &Captures) -> Option<usize> {
    let mut sharing = names.iter().filter(|(n, _)| n == name).map(|(_, i)| *i);
    let first = sharing.next()?;
    Some(std::iter::once(first).chain(sharing).find(|i| captures[*i].is_some()).unwrap_or(first))
}

/// Names in order of first appearance, each with the group that took part.
pub fn named_groups<'a>(names: &'a [(String, usize)], captures: &Captures) -> Vec<(&'a str, usize)> {
    let mut out: Vec<(&str, usize)> = Vec::new();
    for (name, _) in names {
        if !out.iter().any(|(seen, _)| seen == name) {
            out.push((name, named_index(names, name, captures).unwrap_or(0)));
        }
    }
    out
}

/// Expands a replacement template (`$&`, `$1`, `$<name>`, `` $` ``, `$'`, `$$`) for one match of `text`.
pub fn expand_replacement(template: &JsStr, text: &JsStr, captures: &Captures, names: &[(String, usize)]) -> JsStr {
    let template = template.to_units();
    let (start, end) = captures[0].unwrap_or((0, 0));
    let groups = captures.len() - 1;
    let mut out = TextBuilder::default();
    let digit = |at: usize| template.get(at).and_then(|&unit| char::from_u32(u32::from(unit))).and_then(|c| c.to_digit(10));
    let is = |at: usize, c: char| template.get(at) == Some(&(c as u16));
    let mut push_span = |out: &mut TextBuilder, span: Option<(usize, usize)>| {
        if let Some((from, to)) = span {
            out.push_js(&text.slice_units(from, to));
        }
    };
    let mut i = 0;
    while i < template.len() {
        if !is(i, '$') || i + 1 >= template.len() {
            out.push_unit(template[i]);
            i += 1;
            continue;
        }
        match char::from_u32(u32::from(template[i + 1])).unwrap_or('\0') {
            '$' => {
                out.push("$");
                i += 2;
            }
            '&' => {
                push_span(&mut out, Some((start, end)));
                i += 2;
            }
            '`' => {
                push_span(&mut out, Some((0, start)));
                i += 2;
            }
            '\'' => {
                push_span(&mut out, Some((end, text.units())));
                i += 2;
            }
            '0'..='9' => {
                let one = digit(i + 1).unwrap_or(0) as usize;
                let two = digit(i + 2).map(|d| one * 10 + d as usize);
                if let Some(two) = two.filter(|two| (1..=groups).contains(two)) {
                    push_span(&mut out, captures[two]);
                    i += 3;
                } else if (1..=groups).contains(&one) {
                    push_span(&mut out, captures[one]);
                    i += 2;
                } else {
                    out.push("$");
                    i += 1;
                }
            }
            '<' if !names.is_empty() => match template[i + 2..].iter().position(|&unit| unit == '>' as u16) {
                Some(close) => {
                    let name = JsStr::from_units(&template[i + 2..i + 2 + close]);
                    if let Some(index) = named_index(names, name.as_str(), captures) {
                        push_span(&mut out, captures[index]);
                    }
                    i += close + 3;
                }
                None => {
                    out.push("$");
                    i += 1;
                }
            },
            _ => {
                out.push("$");
                i += 1;
            }
        }
    }
    out.finish_js()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(pattern: &str, flags: &str) -> Result<Regex, String> {
        Regex::new(&JsStr::from(pattern), flags)
    }

    fn find(pattern: &str, flags: &str, text: &str) -> Option<Vec<Option<String>>> {
        let units: Vec<u16> = text.encode_utf16().collect();
        let regex = build(pattern, flags).unwrap();
        regex.exec_at(Subject::Units(&units), 0).map(|caps| caps.into_iter().map(|span| span.map(|(s, e)| String::from_utf16_lossy(&units[s..e]))).collect())
    }

    #[test]
    fn modifiers_change_flags_inside_their_group() {
        assert_eq!(whole("(?i:a)b", "", "Ab").as_deref(), Some("Ab"));
        assert_eq!(whole("(?i:a)b", "", "AB"), None);
        assert_eq!(whole("(?-i:a)b", "i", "aB").as_deref(), Some("aB"));
        assert_eq!(whole("(?-i:a)b", "i", "AB"), None);
        assert_eq!(whole("(?i:b|c)d", "", "xBd").as_deref(), Some("Bd"));
        assert_eq!(whole("(?-i:b|c)d", "i", "BdcD").as_deref(), Some("cD"));
        assert_eq!(whole("(a)(?i:\\1)\\1", "", "aAa").as_deref(), Some("aAa"));
        assert_eq!(whole("(a)(?i:\\1)\\1", "", "aAA"), None);
        assert_eq!(whole("(?s:.)", "", "\n").as_deref(), Some("\n"));
        assert_eq!(whole("(?-s:.)", "s", "\n"), None);
    }

    #[test]
    fn names_may_repeat_across_alternatives() {
        let caps = find("(?<x>a)|(?<x>b)", "", "b").unwrap();
        assert_eq!(caps[2].as_deref(), Some("b"));
        assert_eq!(whole("(?:(?<x>a)|(?<x>b))\\k<x>", "", "bb").as_deref(), Some("bb"));
        assert_eq!(whole("(?:(?<x>a)|(?<x>b))\\k<x>", "", "ba"), None);
    }

    #[test]
    fn huge_counts_are_looped_not_unrolled() {
        assert!(build("b{9007199254740991}", "u").is_ok());
        assert_eq!(whole("a{100}", "", &"a".repeat(120)).map(|m| m.len()), Some(100));
        assert_eq!(whole("(?:ab?){2,20}?c", "", "abaabac").as_deref(), Some("abaabac"));
        assert_eq!(whole("(?:a*){3,}b", "", "aab").as_deref(), Some("aab"));
    }

    fn whole(pattern: &str, flags: &str, text: &str) -> Option<String> {
        find(pattern, flags, text).and_then(|caps| caps[0].clone())
    }

    #[test]
    fn groups_capture_their_spans() {
        let caps = find(r"^([a-zA-Z][a-zA-Z0-9+.\-]*):(.*)$", "", "https://a.b/c").unwrap();
        assert_eq!(caps[1].as_deref(), Some("https"));
        assert_eq!(caps[2].as_deref(), Some("//a.b/c"));
    }

    #[test]
    fn quantifiers_are_greedy_or_lazy() {
        assert_eq!(whole("a+", "", "baaa").as_deref(), Some("aaa"));
        assert_eq!(whole("a+?", "", "baaa").as_deref(), Some("a"));
        assert_eq!(whole(r"\d{2,3}", "", "x12345").as_deref(), Some("123"));
        assert_eq!(whole("<.*?>", "", "<a><b>").as_deref(), Some("<a>"));
        assert_eq!(whole("(a|ab)(c|bcd)(d*)", "", "abcd").as_deref(), Some("abcd"));
    }

    #[test]
    fn empty_loops_terminate() {
        assert_eq!(whole("(a*)*", "", "b").as_deref(), Some(""));
        assert_eq!(whole("(?:a?)+?b", "", "aab").as_deref(), Some("aab"));
    }

    #[test]
    fn lookaround_and_backrefs() {
        assert_eq!(whole(r"\w+(?=!)", "", "hi there!").as_deref(), Some("there"));
        assert_eq!(whole(r"(?<!\$)\b\d+", "", "$4 5").as_deref(), Some("5"));
        assert_eq!(whole(r"(?<=\$)\d+", "", "a $42").as_deref(), Some("42"));
        assert_eq!(whole(r"(\w)\1", "", "abccd").as_deref(), Some("cc"));
        assert_eq!(whole(r"(?<q>['\x22]).*?\k<q>", "", "say 'hi' now").as_deref(), Some("'hi'"));
    }

    #[test]
    fn flags_change_matching() {
        assert_eq!(whole("abc", "i", "xABC").as_deref(), Some("ABC"));
        assert_eq!(whole("[a-z]+", "i", "ÀBc").as_deref(), Some("Bc"));
        assert_eq!(whole("^b", "m", "a\nb").as_deref(), Some("b"));
        assert!(whole("^b", "", "a\nb").is_none());
        assert_eq!(whole("a.b", "s", "a\nb").as_deref(), Some("a\nb"));
        assert_eq!(whole(r"\p{Script=Hangul}+", "u", "x한글y").as_deref(), Some("한글"));
        assert_eq!(whole(r"\u{1F600}", "u", "a😀").as_deref(), Some("😀"));
    }

    #[test]
    fn annex_b_literals() {
        assert_eq!(whole("a{", "", "a{").as_deref(), Some("a{"));
        assert_eq!(whole("]", "", "x]").as_deref(), Some("]"));
        assert_eq!(whole(r"\8", "", "8").as_deref(), Some("8"));
    }

    #[test]
    fn unicode_property_escapes_use_the_ucd_tables() {
        assert_eq!(whole(r"\p{Lu}+", "u", "abCDe"), Some("CD".to_string()));
        assert_eq!(whole(r"\p{L}+", "u", "1ab\u{5B57}"), Some("ab\u{5B57}".to_string()));
        assert_eq!(whole(r"\p{Nd}", "u", "x\u{0663}"), Some("\u{0663}".to_string()));
        assert_eq!(whole(r"\p{Script=Hangul}+", "u", "a\u{D55C}\u{AD6D}b"), Some("\u{D55C}\u{AD6D}".to_string()));
        assert_eq!(whole(r"\p{sc=Grek}", "u", "a\u{3B2}"), Some("\u{3B2}".to_string()));
        assert_eq!(whole(r"\p{Script_Extensions=Latin}", "u", "\u{3B1}a"), Some("a".to_string()));
        assert_eq!(whole(r"\p{Alphabetic}", "u", "1\u{E9}"), Some("\u{E9}".to_string()));
        assert_eq!(whole(r"\p{Emoji}", "u", "a\u{1F600}"), Some("\u{1F600}".to_string()));
        assert_eq!(whole(r"\p{White_Space}", "u", "a b"), Some(" ".to_string()));
        assert_eq!(whole(r"\P{L}+", "u", "ab12"), Some("12".to_string()));
        assert_eq!(whole(r"\p{ID_Start}", "u", "1a"), Some("a".to_string()));
        assert_eq!(whole(r"\p{AHex}+", "u", "xf9"), Some("f9".to_string()));
        assert_eq!(whole(r"\p{Assigned}", "u", "\u{378}b"), Some("b".to_string()));
        assert!(build(r"\p{Foo}", "u").is_err());
        assert!(build(r"\p{Lu}", "").is_ok());
    }

    #[test]
    fn invalid_patterns_are_errors() {
        assert!(build("(", "").is_err());
        assert!(build("a**", "").is_err());
        assert!(build("[b-a]", "").is_err());
        assert!(build("a", "gg").is_err());
        assert!(build(r"\p{Nope}", "u").is_err());
    }

    #[test]
    fn catastrophic_patterns_give_up() {
        let text = "a".repeat(40) + "!";
        assert!(whole("(a+)+$", "", &text).is_none());
    }

    #[test]
    fn replacement_templates_expand() {
        let text = JsStr::from("John Smith");
        let regex = build(r"(?<first>\w+)\s(\w+)", "").unwrap();
        let caps = regex.exec_at(Subject::Ascii(b"John Smith"), 0).unwrap();
        let expanded = expand_replacement(&JsStr::from("$2, $<first> [$&] $$"), &text, &caps, &regex.names);
        assert_eq!(expanded.as_str(), "Smith, John [John Smith] $");
    }

    #[test]
    fn lookbehind_runs_right_to_left() {
        let caps = find("(?<=([ab]+)([bc]+))$", "", "abc").unwrap();
        assert_eq!(caps[1].as_deref(), Some("a"));
        assert_eq!(caps[2].as_deref(), Some("bc"));
        assert_eq!(whole("(?<=\\1(a))b", "", "aab").as_deref(), Some("b"));
        assert_eq!(whole("(?<!abc)\\w\\w\\w", "", "abcdef").as_deref(), Some("abc"));
    }

    #[test]
    fn unicode_reads_code_points() {
        assert_eq!(whole("^.$", "u", "\u{1F600}").as_deref(), Some("\u{1F600}"));
        assert!(whole("^.$", "", "\u{1F600}").is_none());
        assert!(whole("\\udf06", "u", "\u{1D306}").is_none());
        assert_eq!(whole("\\udf06", "", "\u{1D306}").map(|m| m.encode_utf16().count()), Some(1));
        assert_eq!(whole("[\u{1F600}-\u{1F64F}]", "u", "x\u{1F610}").as_deref(), Some("\u{1F610}"));
    }

    #[test]
    fn case_folding_follows_the_mode() {
        assert_eq!(whole("\u{17F}", "iu", "s").as_deref(), Some("s"));
        assert!(whole("\u{17F}", "i", "s").is_none());
        assert_eq!(whole("\\u212a", "iu", "k").as_deref(), Some("k"));
        assert_eq!(whole("[^\\W]", "iu", "\u{17F}").as_deref(), Some("\u{17F}"));
        assert_eq!(whole("\u{3C3}", "i", "\u{3C2}").as_deref(), Some("\u{3C2}"));
    }

    #[test]
    fn set_notation_with_v() {
        assert_eq!(whole("[\\w--[a-c]]+", "v", "abcdef").as_deref(), Some("def"));
        assert_eq!(whole("[[a-z]&&[aeiou]]+", "v", "xaeiy").as_deref(), Some("aei"));
        assert_eq!(whole("[\\q{abc|d}x]", "v", "zabc").as_deref(), Some("abc"));
        assert_eq!(whole("^\\p{Emoji_Keycap_Sequence}$", "v", "1\u{FE0F}\u{20E3}").map(|m| m.chars().count()), Some(3));
        assert_eq!(whole("^\\p{RGI_Emoji}$", "v", "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}").map(|m| m.chars().count()), Some(5));
        assert!(whole("^[^\\q{a}]$", "v", "a").is_none());
    }
}
