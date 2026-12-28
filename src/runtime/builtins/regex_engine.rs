//! ECMAScript regular expressions, from scratch.
//!
//! A pattern is parsed into a tree, compiled into a small instruction
//! program and run by a backtracking machine with an explicit stack, so
//! long inputs cannot overflow the native stack. Supported: alternation,
//! greedy and lazy quantifiers, capturing, non-capturing and named groups,
//! backreferences (numbered and named), lookahead and lookbehind, character
//! classes and escapes, `\p{..}` properties, and the `d g i m s u v y`
//! flags. Positions are character indices, as Liora strings index.

use super::regex_unicode::{self, Property};
use std::cell::RefCell;
use crate::fast_hash::HashMap;
use std::rc::Rc;

/// Backtracking steps one match attempt may take before giving up.
const STEP_LIMIT: u64 = 50_000_000;
/// Instructions a compiled pattern may have (bounds `{n,m}` expansion).
const PROGRAM_LIMIT: usize = 200_000;
const UNROLLED_COUNT: u32 = 8;
/// Groups inside each other.
pub(crate) const DEEPEST_GROUP: usize = 250;

#[derive(Clone, Copy, Default, Debug)]
pub struct Flags {
    pub global: bool,
    pub ignore_case: bool,
    pub multiline: bool,
    pub dot_all: bool,
    pub unicode: bool,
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
                'u' | 'v' => &mut flags.unicode,
                'y' => &mut flags.sticky,
                'd' => &mut flags.has_indices,
                other => return Err(format!("Invalid regular expression flags '{other}'")),
            };
            if *slot {
                return Err(format!("Duplicate regular expression flag '{c}'"));
            }
            *slot = true;
        }
        Ok(flags)
    }
}

#[derive(Clone, Debug)]
enum ClassItem {
    Range(char, char),
    Digit(bool),
    Word(bool),
    Space(bool),
    Property(Property, bool),
}


#[derive(Clone, Debug)]
struct Class {
    items: Vec<ClassItem>,
    negated: bool,
}

#[derive(Clone, Debug)]
enum Node {
    Empty,
    Char(char),
    Any,
    Class(Class),
    Start,
    End,
    WordBoundary(bool),
    Group(Box<Node>, Option<usize>),
    Look { behind: bool, negate: bool, node: Box<Node> },
    Backref(usize),
    NamedBackref(String),
    Repeat { node: Box<Node>, min: u32, max: Option<u32>, greedy: bool },
    Concat(Vec<Node>),
    Alt(Vec<Node>),
    /// A group whose modifiers change `i`, `m` or `s` inside it.
    Scoped(Flags, Box<Node>),
}

struct Parser<'a> {
    chars: &'a [char],
    pos: usize,
    flags: Flags,
    groups: usize,
    names: Vec<(String, usize)>,
    /// Capturing groups in the whole pattern, for telling `\10` from octal.
    total_groups: usize,
    /// Groups not closed yet.
    open: usize,
}

fn syntax(message: &str) -> String {
    format!("Invalid regular expression: {message}")
}

fn count_groups(chars: &[char]) -> (usize, bool) {
    let (mut count, mut named, mut i, mut in_class) = (0, false, 0, false);
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 1,
            '[' => in_class = true,
            ']' => in_class = false,
            '(' if !in_class => {
                if chars.get(i + 1) != Some(&'?') {
                    count += 1;
                } else if chars.get(i + 2) == Some(&'<') && !matches!(chars.get(i + 3), Some('=') | Some('!')) {
                    count += 1;
                    named = true;
                }
            }
            _ => {}
        }
        i += 1;
    }
    (count, named)
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn disjunction(&mut self) -> Result<Node, String> {
        if self.open >= DEEPEST_GROUP {
            return Err(syntax("groups nest too deeply"));
        }
        self.open += 1;
        let mut alternatives = vec![self.alternative()?];
        while self.eat('|') {
            alternatives.push(self.alternative()?);
        }
        self.open -= 1;
        Ok(if alternatives.len() == 1 { alternatives.pop().unwrap_or(Node::Empty) } else { Node::Alt(alternatives) })
    }

    fn alternative(&mut self) -> Result<Node, String> {
        let mut terms = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let atom = self.term()?;
            terms.push(atom);
        }
        Ok(match terms.len() {
            0 => Node::Empty,
            1 => terms.pop().unwrap_or(Node::Empty),
            _ => Node::Concat(terms),
        })
    }

    fn term(&mut self) -> Result<Node, String> {
        let start = self.pos;
        let atom = match self.peek() {
            Some('^') => {
                self.pos += 1;
                return Ok(Node::Start);
            }
            Some('$') => {
                self.pos += 1;
                return Ok(Node::End);
            }
            Some('\\') if matches!(self.chars.get(self.pos + 1), Some('b') | Some('B')) => {
                let negate = self.chars[self.pos + 1] == 'B';
                self.pos += 2;
                return Ok(Node::WordBoundary(!negate));
            }
            Some('(') => self.group()?,
            Some('.') => {
                self.pos += 1;
                Node::Any
            }
            Some('[') => Node::Class(self.class()?),
            Some('\\') => self.atom_escape()?,
            Some(c @ ('*' | '+' | '?')) => return Err(syntax(&format!("Nothing to repeat '{c}'"))),
            Some('{') if self.flags.unicode => return Err(syntax("Lone quantifier brackets")),
            Some(c) => {
                self.pos += 1;
                Node::Char(c)
            }
            None => return Err(syntax("unexpected end")),
        };
        // Lookbehinds and (in unicode mode) lookaheads cannot be quantified.
        if let Node::Look { behind, .. } = &atom
            && (*behind || self.flags.unicode)
            && matches!(self.peek(), Some('*' | '+' | '?' | '{'))
            && self.quantifier_ahead()
        {
            return Err(syntax("Invalid quantifier on an assertion"));
        }
        let _ = start;
        self.quantified(atom)
    }

    /// Whether a `{` here starts a valid `{n}`, `{n,}` or `{n,m}`.
    fn quantifier_ahead(&self) -> bool {
        if self.peek() != Some('{') {
            return true;
        }
        let mut i = self.pos + 1;
        let digits = |i: &mut usize| {
            let start = *i;
            while self.chars.get(*i).is_some_and(|c| c.is_ascii_digit()) {
                *i += 1;
            }
            *i > start
        };
        if !digits(&mut i) {
            return false;
        }
        if self.chars.get(i) == Some(&',') {
            i += 1;
            digits(&mut i);
        }
        self.chars.get(i) == Some(&'}')
    }

    fn number(&mut self) -> u32 {
        let mut value: u64 = 0;
        while let Some(d) = self.peek().and_then(|c| c.to_digit(10)) {
            value = (value * 10 + u64::from(d)).min(u64::from(u32::MAX));
            self.pos += 1;
        }
        value as u32
    }

    fn quantified(&mut self, atom: Node) -> Result<Node, String> {
        let (min, max) = match self.peek() {
            Some('*') => {
                self.pos += 1;
                (0, None)
            }
            Some('+') => {
                self.pos += 1;
                (1, None)
            }
            Some('?') => {
                self.pos += 1;
                (0, Some(1))
            }
            Some('{') if self.quantifier_ahead() => {
                self.pos += 1;
                let min = self.number();
                let max = if self.eat(',') {
                    if self.peek() == Some('}') { None } else { Some(self.number()) }
                } else {
                    Some(min)
                };
                self.eat('}');
                if max.is_some_and(|max| max < min) {
                    return Err(syntax("numbers out of order in {} quantifier"));
                }
                (min, max)
            }
            _ => return Ok(atom),
        };
        let greedy = !self.eat('?');
        if matches!(atom, Node::Start | Node::End | Node::WordBoundary(_)) {
            return Err(syntax("Nothing to repeat"));
        }
        Ok(Node::Repeat { node: Box::new(atom), min, max, greedy })
    }

    fn group(&mut self) -> Result<Node, String> {
        self.pos += 1;
        let node = if self.eat('?') {
            match self.peek() {
                Some(':') => {
                    self.pos += 1;
                    let inner = self.disjunction()?;
                    Node::Group(Box::new(inner), None)
                }
                Some('=') | Some('!') => {
                    let negate = self.peek() == Some('!');
                    self.pos += 1;
                    Node::Look { behind: false, negate, node: Box::new(self.disjunction()?) }
                }
                Some('<') if matches!(self.chars.get(self.pos + 1), Some('=') | Some('!')) => {
                    let negate = self.chars[self.pos + 1] == '!';
                    self.pos += 2;
                    Node::Look { behind: true, negate, node: Box::new(self.disjunction()?) }
                }
                Some('<') => {
                    self.pos += 1;
                    let name = self.group_name()?;
                    self.groups += 1;
                    let index = self.groups;
                    self.names.push((name, index));
                    Node::Group(Box::new(self.disjunction()?), Some(index))
                }
                Some(c) if c.is_ascii_alphabetic() || c == '-' => {
                    let mut scoped = self.flags;
                    let mut enable = true;
                    while let Some(c) = self.peek().filter(|c| c.is_ascii_alphabetic() || *c == '-') {
                        match c {
                            '-' => enable = false,
                            'i' => scoped.ignore_case = enable,
                            'm' => scoped.multiline = enable,
                            's' => scoped.dot_all = enable,
                            _ => return Err(syntax("Invalid flags in group")),
                        }
                        self.pos += 1;
                    }
                    if !self.eat(':') {
                        return Err(syntax("Invalid group"));
                    }
                    let outer = std::mem::replace(&mut self.flags, scoped);
                    let inner = self.disjunction();
                    self.flags = outer;
                    Node::Scoped(scoped, Box::new(inner?))
                }
                _ => return Err(syntax("Invalid group")),
            }
        } else {
            self.groups += 1;
            let index = self.groups;
            Node::Group(Box::new(self.disjunction()?), Some(index))
        };
        if !self.eat(')') {
            return Err(syntax("Unterminated group"));
        }
        Ok(node)
    }

    fn group_name(&mut self) -> Result<String, String> {
        let mut name = String::new();
        loop {
            match self.peek() {
                Some('>') => {
                    self.pos += 1;
                    break;
                }
                Some('\\') => {
                    self.pos += 1;
                    if !self.eat('u') {
                        return Err(syntax("Invalid capture group name"));
                    }
                    let c = self.unicode_escape_body(true).ok_or_else(|| syntax("Invalid capture group name"))?;
                    name.push(c);
                }
                Some(c) if c == '$' || c == '_' || c.is_alphanumeric() || c == '\u{200c}' || c == '\u{200d}' => {
                    if name.is_empty() && c.is_ascii_digit() {
                        return Err(syntax("Invalid capture group name"));
                    }
                    name.push(c);
                    self.pos += 1;
                }
                _ => return Err(syntax("Invalid capture group name")),
            }
        }
        if name.is_empty() {
            return Err(syntax("Invalid capture group name"));
        }
        Ok(name)
    }

    fn hex(&mut self, digits: usize) -> Option<u32> {
        let mut value = 0;
        for offset in 0..digits {
            let d = self.chars.get(self.pos + offset)?.to_digit(16)?;
            value = value * 16 + d;
        }
        self.pos += digits;
        Some(value)
    }

    /// After `\u`: `XXXX` (pairing surrogates) or, in unicode mode, `{X..}`.
    fn unicode_escape_body(&mut self, braces_allowed: bool) -> Option<char> {
        if (self.flags.unicode || braces_allowed) && self.peek() == Some('{') {
            let save = self.pos;
            self.pos += 1;
            let mut value: u32 = 0;
            let mut any = false;
            while let Some(d) = self.peek().and_then(|c| c.to_digit(16)) {
                value = value.saturating_mul(16).saturating_add(d);
                any = true;
                self.pos += 1;
            }
            if any && self.eat('}') && value <= 0x10FFFF {
                return char::from_u32(value).or(Some('\u{FFFD}'));
            }
            self.pos = save;
            return None;
        }
        let high = self.hex(4)?;
        if (0xD800..0xDC00).contains(&high) && self.chars.get(self.pos) == Some(&'\\') && self.chars.get(self.pos + 1) == Some(&'u') {
            let save = self.pos;
            self.pos += 2;
            if let Some(low) = self.hex(4)
                && (0xDC00..0xE000).contains(&low)
            {
                return char::from_u32(0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00));
            }
            self.pos = save;
        }
        Some(char::from_u32(high).unwrap_or('\u{FFFD}'))
    }

    /// An escape usable both inside and outside classes. `None` when the
    /// character after `\` is not one of these.
    fn character_escape(&mut self, in_class: bool) -> Result<Option<CharOrClass>, String> {
        let Some(c) = self.peek() else {
            return Err(syntax("\\ at end of pattern"));
        };
        self.pos += 1;
        let item = match c {
            'd' => CharOrClass::Class(ClassItem::Digit(true)),
            'D' => CharOrClass::Class(ClassItem::Digit(false)),
            'w' => CharOrClass::Class(ClassItem::Word(true)),
            'W' => CharOrClass::Class(ClassItem::Word(false)),
            's' => CharOrClass::Class(ClassItem::Space(true)),
            'S' => CharOrClass::Class(ClassItem::Space(false)),
            't' => CharOrClass::Char('\t'),
            'n' => CharOrClass::Char('\n'),
            'v' => CharOrClass::Char('\u{0B}'),
            'f' => CharOrClass::Char('\u{0C}'),
            'r' => CharOrClass::Char('\r'),
            'b' if in_class => CharOrClass::Char('\u{08}'),
            '-' if in_class => CharOrClass::Char('-'),
            '0' if !self.peek().is_some_and(|d| d.is_ascii_digit()) => CharOrClass::Char('\0'),
            'c' => match self.peek() {
                Some(letter) if letter.is_ascii_alphabetic() => {
                    self.pos += 1;
                    CharOrClass::Char(char::from_u32(letter as u32 % 32).unwrap_or('\0'))
                }
                _ if self.flags.unicode => return Err(syntax("Invalid unicode escape")),
                _ => {
                    self.pos -= 1;
                    CharOrClass::Char('\\')
                }
            },
            'x' => match self.hex(2) {
                Some(value) => CharOrClass::Char(char::from_u32(value).unwrap_or('\0')),
                None if self.flags.unicode => return Err(syntax("Invalid escape")),
                None => CharOrClass::Char('x'),
            },
            'u' => match self.unicode_escape_body(false) {
                Some(value) => CharOrClass::Char(value),
                None if self.flags.unicode => return Err(syntax("Invalid Unicode escape")),
                None => CharOrClass::Char('u'),
            },
            'p' | 'P' if self.flags.unicode => {
                let negate = c == 'P';
                if !self.eat('{') {
                    return Err(syntax("Invalid property name"));
                }
                let start = self.pos;
                while self.peek().is_some_and(|c| c != '}') {
                    self.pos += 1;
                }
                let name: String = self.chars[start..self.pos].iter().collect();
                if !self.eat('}') {
                    return Err(syntax("Invalid property name"));
                }
                let property = regex_unicode::parse(&name).ok_or_else(|| syntax("Invalid property name"))?;
                CharOrClass::Class(ClassItem::Property(property, !negate))
            }
            '1'..='9' if !in_class => {
                self.pos -= 1;
                return Ok(None);
            }
            '0'..='7' if !self.flags.unicode => {
                // Annex B legacy octal escape.
                let mut value = c.to_digit(8).unwrap_or(0);
                for _ in 0..2 {
                    match self.peek().and_then(|d| d.to_digit(8)) {
                        Some(d) if value * 8 + d <= 0o377 => {
                            value = value * 8 + d;
                            self.pos += 1;
                        }
                        _ => break,
                    }
                }
                CharOrClass::Char(char::from_u32(value).unwrap_or('\0'))
            }
            'k' if !in_class => {
                self.pos -= 1;
                return Ok(None);
            }
            other => {
                if self.flags.unicode && (other.is_ascii_alphanumeric()) {
                    return Err(syntax("Invalid escape"));
                }
                CharOrClass::Char(other)
            }
        };
        Ok(Some(item))
    }

    fn atom_escape(&mut self) -> Result<Node, String> {
        self.pos += 1;
        if let Some(item) = self.character_escape(false)? {
            return Ok(match item {
                CharOrClass::Char(c) => Node::Char(c),
                CharOrClass::Class(item) => Node::Class(Class { items: vec![item], negated: false }),
            });
        }
        match self.peek() {
            Some('k') => {
                self.pos += 1;
                let named_pattern = !self.names.is_empty() || count_groups(self.chars).1;
                if self.peek() == Some('<') && (named_pattern || self.flags.unicode) {
                    self.pos += 1;
                    let name = self.group_name()?;
                    Ok(Node::NamedBackref(name))
                } else if self.flags.unicode || named_pattern {
                    Err(syntax("Invalid named reference"))
                } else {
                    Ok(Node::Char('k'))
                }
            }
            Some(_) => {
                let start = self.pos;
                let number = self.number() as usize;
                if number <= self.total_groups {
                    return Ok(Node::Backref(number));
                }
                if self.flags.unicode {
                    return Err(syntax("Invalid escape"));
                }
                // Annex B: not a group number, so an octal escape or a digit.
                self.pos = start;
                let first = self.chars[start];
                if first == '8' || first == '9' {
                    self.pos += 1;
                    return Ok(Node::Char(first));
                }
                self.pos += 1;
                let mut value = first.to_digit(8).unwrap_or(0);
                for _ in 0..2 {
                    match self.peek().and_then(|d| d.to_digit(8)) {
                        Some(d) if value * 8 + d <= 0o377 => {
                            value = value * 8 + d;
                            self.pos += 1;
                        }
                        _ => break,
                    }
                }
                Ok(Node::Char(char::from_u32(value).unwrap_or('\0')))
            }
            None => Err(syntax("\\ at end of pattern")),
        }
    }

    fn class(&mut self) -> Result<Class, String> {
        self.pos += 1;
        let negated = self.eat('^');
        let mut items = Vec::new();
        loop {
            let Some(c) = self.peek() else {
                return Err(syntax("Unterminated character class"));
            };
            if c == ']' {
                self.pos += 1;
                break;
            }
            let low = self.class_atom()?;
            if self.peek() == Some('-') && self.chars.get(self.pos + 1).is_some_and(|c| *c != ']') {
                self.pos += 1;
                let high = self.class_atom()?;
                match (low, high) {
                    (CharOrClass::Char(a), CharOrClass::Char(b)) => {
                        if a > b {
                            return Err(syntax("Range out of order in character class"));
                        }
                        items.push(ClassItem::Range(a, b));
                    }
                    (a, b) => {
                        if self.flags.unicode {
                            return Err(syntax("Invalid character class"));
                        }
                        for part in [a, b] {
                            items.push(part.into_item());
                        }
                        items.push(ClassItem::Range('-', '-'));
                    }
                }
            } else {
                items.push(low.into_item());
            }
        }
        Ok(Class { items, negated })
    }

    fn class_atom(&mut self) -> Result<CharOrClass, String> {
        let c = self.peek().ok_or_else(|| syntax("Unterminated character class"))?;
        self.pos += 1;
        if c != '\\' {
            return Ok(CharOrClass::Char(c));
        }
        match self.character_escape(true)? {
            Some(item) => Ok(item),
            None => Err(syntax("Invalid class escape")),
        }
    }
}

enum CharOrClass {
    Char(char),
    Class(ClassItem),
}

impl CharOrClass {
    fn into_item(self) -> ClassItem {
        match self {
            Self::Char(c) => ClassItem::Range(c, c),
            Self::Class(item) => item,
        }
    }
}

fn is_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

pub(crate) fn is_space(c: char) -> bool {
    matches!(c, '\t' | '\u{0B}' | '\u{0C}' | ' ' | '\u{A0}' | '\u{FEFF}' | '\u{1680}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\n' | '\r')
        || ('\u{2000}'..='\u{200A}').contains(&c)
}

/// Case folding as the spec's Canonicalize: simple uppercase mapping.
fn fold(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_uppercase();
    }
    let mut upper = c.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(u), None) if (u as u32) >= 128 || (c as u32) < 128 => u,
        _ => c,
    }
}

impl Class {
    fn matches(&self, c: char, ignore_case: bool) -> bool {
        let hit = self.items.iter().any(|item| item_matches(item, c))
            || ignore_case && {
                let folded = fold(c);
                let lower = c.to_lowercase().next().unwrap_or(c);
                self.items.iter().any(|item| item_matches(item, folded) || item_matches(item, lower) || folds_into(item, folded))
            };
        hit != self.negated
    }
}

fn folds_into(item: &ClassItem, folded: char) -> bool {
    // A small range whose folded members include `folded` (`[a-z]` with /i).
    if let ClassItem::Range(a, b) = item
        && (*b as u32).saturating_sub(*a as u32) <= 512
    {
        return (*a..=*b).any(|member| fold(member) == folded);
    }
    false
}

fn item_matches(item: &ClassItem, c: char) -> bool {
    match item {
        ClassItem::Range(a, b) => *a <= c && c <= *b,
        ClassItem::Digit(yes) => c.is_ascii_digit() == *yes,
        ClassItem::Word(yes) => is_word(c) == *yes,
        ClassItem::Space(yes) => is_space(c) == *yes,
        ClassItem::Property(property, yes) => regex_unicode::matches(*property, c) == *yes,
    }
}

#[derive(Clone, Debug)]
enum Inst {
    Char(char),
    /// The folded form of a character matched without regard to case.
    Folded(char),
    Any { dot_all: bool },
    Class { index: usize, ignore_case: bool },
    Start { multiline: bool },
    End { multiline: bool },
    WordBoundary(bool),
    /// Try `.0` first, `.1` on backtrack.
    Split(usize, usize),
    Jmp(usize),
    Save(usize),
    /// A reference to groups, several when alternatives share a name: the one that took part.
    Backref { groups: (u32, u32), ignore_case: bool },
    /// Lookaround whose body is `[pc + 1, end)`, ending in `Match`.
    Look { behind: bool, negate: bool, end: usize },
    /// Remember the position for an empty-iteration check.
    Mark(usize),
    /// Fail when a loop iteration consumed nothing.
    Progress(usize),
    /// Reset the captures `[from, to)` at the start of an iteration.
    ClearCaptures(usize, usize),
    /// Start a counted loop: its counter is zero.
    Reset(usize),
    /// Head of a counted loop with its body at `pc + 1`: enter it again or leave to `exit`.
    Loop { counter: u32, min: u32, max: u32, greedy: bool, exit: u32 },
    /// Start of one iteration of a counted loop, whose position mark is the register after the counter.
    Enter { counter: u32 },
    /// End of an iteration: an optional one that consumed nothing fails.
    LoopEnd { counter: u32, min: u32, head: u32 },
    Match,
}

struct Compiler {
    flags: Flags,
    shared: Vec<usize>,
    program: Vec<Inst>,
    classes: Vec<Class>,
    registers: usize,
}

fn captures_in(node: &Node, out: &mut (usize, usize)) {
    match node {
        Node::Group(inner, index) => {
            if let Some(index) = index {
                out.0 = out.0.min(*index);
                out.1 = out.1.max(*index + 1);
            }
            captures_in(inner, out);
        }
        Node::Look { node, .. } | Node::Repeat { node, .. } | Node::Scoped(_, node) => captures_in(node, out),
        Node::Concat(nodes) | Node::Alt(nodes) => nodes.iter().for_each(|n| captures_in(n, out)),
        _ => {}
    }
}

impl Compiler {
    fn emit(&mut self, inst: Inst) -> Result<usize, String> {
        if self.program.len() >= PROGRAM_LIMIT {
            return Err(syntax("pattern too large"));
        }
        self.program.push(inst);
        Ok(self.program.len() - 1)
    }

    fn compile(&mut self, node: &Node, names: &[(String, usize)]) -> Result<(), String> {
        match node {
            Node::Empty => {}
            Node::Char(c) => {
                self.emit(if self.flags.ignore_case { Inst::Folded(fold(*c)) } else { Inst::Char(*c) })?;
            }
            Node::Any => {
                self.emit(Inst::Any { dot_all: self.flags.dot_all })?;
            }
            Node::Class(class) => {
                self.classes.push(class.clone());
                self.emit(Inst::Class { index: self.classes.len() - 1, ignore_case: self.flags.ignore_case })?;
            }
            Node::Start => {
                self.emit(Inst::Start { multiline: self.flags.multiline })?;
            }
            Node::End => {
                self.emit(Inst::End { multiline: self.flags.multiline })?;
            }
            Node::WordBoundary(yes) => {
                self.emit(Inst::WordBoundary(*yes))?;
            }
            Node::Group(inner, index) => match index {
                Some(index) => {
                    self.emit(Inst::Save(index * 2))?;
                    self.compile(inner, names)?;
                    self.emit(Inst::Save(index * 2 + 1))?;
                }
                None => self.compile(inner, names)?,
            },
            Node::Look { behind, negate, node } => {
                let at = self.emit(Inst::Look { behind: *behind, negate: *negate, end: 0 })?;
                self.compile(node, names)?;
                self.emit(Inst::Match)?;
                let end = self.program.len();
                self.program[at] = Inst::Look { behind: *behind, negate: *negate, end };
            }
            Node::Backref(index) => {
                self.shared.push(*index);
                self.backref(self.shared.len() - 1)?;
            }
            Node::NamedBackref(name) => {
                let from = self.shared.len();
                self.shared.extend(names.iter().filter(|(n, _)| n == name).map(|(_, i)| *i));
                if self.shared.len() == from {
                    return Err(syntax("Invalid named capture referenced"));
                }
                self.backref(from)?;
            }
            Node::Concat(nodes) => {
                for node in nodes {
                    self.compile(node, names)?;
                }
            }
            Node::Alt(nodes) => {
                let mut jumps = Vec::new();
                for (i, node) in nodes.iter().enumerate() {
                    if i + 1 < nodes.len() {
                        let split = self.emit(Inst::Split(0, 0))?;
                        self.compile(node, names)?;
                        jumps.push(self.emit(Inst::Jmp(0))?);
                        let next = self.program.len();
                        self.program[split] = Inst::Split(split + 1, next);
                    } else {
                        self.compile(node, names)?;
                    }
                }
                let end = self.program.len();
                for jump in jumps {
                    self.program[jump] = Inst::Jmp(end);
                }
            }
            Node::Scoped(scoped, inner) => {
                let outer = std::mem::replace(&mut self.flags, *scoped);
                let compiled = self.compile(inner, names);
                self.flags = outer;
                compiled?;
            }
            Node::Repeat { node, min, max, greedy } => self.repeat(node, *min, *max, *greedy, names)?,
        }
        Ok(())
    }

    fn iteration(&mut self, node: &Node, captures: (usize, usize), names: &[(String, usize)]) -> Result<(), String> {
        if captures.0 < captures.1 {
            self.emit(Inst::ClearCaptures(captures.0 * 2, captures.1 * 2))?;
        }
        self.compile(node, names)
    }

    /// A reference to the groups listed in `shared` from `from` on.
    fn backref(&mut self, from: usize) -> Result<usize, String> {
        let groups = (from as u32, self.shared.len() as u32);
        self.emit(Inst::Backref { groups, ignore_case: self.flags.ignore_case })
    }

    fn counted(&mut self, node: &Node, captures: (usize, usize), min: u32, max: Option<u32>, greedy: bool, names: &[(String, usize)]) -> Result<(), String> {
        let register = self.registers;
        let counter = register as u32;
        self.registers += 2;
        self.emit(Inst::Reset(register))?;
        let head = self.emit(Inst::Loop { counter, min, max: max.unwrap_or(u32::MAX), greedy, exit: 0 })?;
        self.emit(Inst::Enter { counter })?;
        self.iteration(node, captures, names)?;
        self.emit(Inst::LoopEnd { counter, min, head: head as u32 })?;
        let exit = self.program.len() as u32;
        self.program[head] = Inst::Loop { counter, min, max: max.unwrap_or(u32::MAX), greedy, exit };
        Ok(())
    }

    fn repeat(&mut self, node: &Node, min: u32, max: Option<u32>, greedy: bool, names: &[(String, usize)]) -> Result<(), String> {
        let mut captures = (usize::MAX, 0);
        captures_in(node, &mut captures);
        if min > UNROLLED_COUNT || max.is_some_and(|max| max > UNROLLED_COUNT) {
            return self.counted(node, captures, min, max, greedy, names);
        }
        for _ in 0..min {
            self.iteration(node, captures, names)?;
        }
        match max {
            None => {
                let register = self.registers;
                self.registers += 1;
                let split = self.emit(Inst::Split(0, 0))?;
                self.emit(Inst::Mark(register))?;
                self.iteration(node, captures, names)?;
                self.emit(Inst::Progress(register))?;
                self.emit(Inst::Jmp(split))?;
                let exit = self.program.len();
                self.program[split] = if greedy { Inst::Split(split + 1, exit) } else { Inst::Split(exit, split + 1) };
            }
            Some(max) => {
                let mut splits = Vec::new();
                for _ in min..max {
                    let register = self.registers;
                    self.registers += 1;
                    splits.push(self.emit(Inst::Split(0, 0))?);
                    self.emit(Inst::Mark(register))?;
                    self.iteration(node, captures, names)?;
                    self.emit(Inst::Progress(register))?;
                }
                let exit = self.program.len();
                for split in splits {
                    self.program[split] = if greedy { Inst::Split(split + 1, exit) } else { Inst::Split(exit, split + 1) };
                }
            }
        }
        Ok(())
    }
}

/// Every character a match can begin with, and whether it is a folded one, or `None` when a match may begin with anything or
/// with nothing.
fn starting_chars(program: &[Inst]) -> Option<Box<[(char, bool)]>> {
    let mut seen = vec![false; program.len()];
    let mut pending = vec![0];
    let mut chars: Vec<(char, bool)> = Vec::new();
    while let Some(pc) = pending.pop() {
        if std::mem::replace(&mut seen[pc], true) {
            continue;
        }
        match &program[pc] {
            inst @ (Inst::Char(c) | Inst::Folded(c)) => {
                let start = (*c, matches!(inst, Inst::Folded(_)));
                if !chars.contains(&start) {
                    chars.push(start);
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

/// A compiled regular expression.
#[derive(Debug)]
pub struct Regex {
    program: Vec<Inst>,
    classes: Vec<Class>,
    registers: usize,
    /// Capturing groups, not counting the whole match.
    pub groups: usize,
    /// Named groups and their indices, in pattern order.
    pub names: Vec<(String, usize)>,
    pub flags: Flags,
    /// The characters a match can start with, when few and known.
    starts: Option<Box<[(char, bool)]>>,
    /// The groups that back references name.
    shared: Vec<usize>,
}

/// Capture spans of one match: index 0 is the whole match.
pub type Captures = Vec<Option<(usize, usize)>>;

enum Undo {
    Branch { pc: usize, pos: usize },
    Slot { slot: usize, old: Option<usize> },
    Register { register: usize, old: usize },
}

struct Run<'a> {
    regex: &'a Regex,
    text: &'a [char],
    slots: Vec<Option<usize>>,
    registers: Vec<usize>,
    steps: u64,
}

impl Run<'_> {
    fn set_slot(&mut self, undo: &mut Vec<Undo>, slot: usize, value: Option<usize>) {
        undo.push(Undo::Slot { slot, old: self.slots[slot] });
        self.slots[slot] = value;
    }

    /// Where the text at `pos` stops repeating what the group captured, or `None` when it differs.
    fn backref(&self, (from, to): (u32, u32), ignore_case: bool, pos: usize) -> Option<usize> {
        let taken = self.regex.shared[from as usize..to as usize].iter().find_map(|index| match (self.slots[index * 2], self.slots[index * 2 + 1]) {
            (Some(start), Some(end)) if start <= end => Some(&self.text[start..end]),
            _ => None,
        });
        let Some(taken) = taken else { return Some(pos) };
        let end = pos + taken.len();
        let here = self.text.get(pos..end)?;
        let same = if ignore_case { taken.iter().zip(here).all(|(a, b)| a == b || fold(*a) == fold(*b)) } else { taken == here };
        same.then_some(end)
    }

    fn word_at(&self, pos: usize) -> bool {
        pos < self.text.len() && is_word(self.text[pos])
    }

    /// Runs from `pc` at `pos`. With `end_at`, only a match ending there
    /// counts (lookbehind bodies). Returns the end of the match.
    fn run(&mut self, mut pc: usize, mut pos: usize, end_at: Option<usize>) -> Option<usize> {
        let mut undo: Vec<Undo> = Vec::new();
        loop {
            self.steps += 1;
            if self.steps > STEP_LIMIT {
                return None;
            }
            let ok = match &self.regex.program[pc] {
                Inst::Char(c) => {
                    if pos < self.text.len() && self.text[pos] == *c {
                        pos += 1;
                        pc += 1;
                        true
                    } else {
                        false
                    }
                }
                Inst::Folded(c) => {
                    if pos < self.text.len() && fold(self.text[pos]) == *c {
                        pos += 1;
                        pc += 1;
                        true
                    } else {
                        false
                    }
                }
                Inst::Any { dot_all } => {
                    if pos < self.text.len() && (*dot_all || !is_line_terminator(self.text[pos])) {
                        pos += 1;
                        pc += 1;
                        true
                    } else {
                        false
                    }
                }
                Inst::Class { index, ignore_case } => {
                    if pos < self.text.len() && self.regex.classes[*index].matches(self.text[pos], *ignore_case) {
                        pos += 1;
                        pc += 1;
                        true
                    } else {
                        false
                    }
                }
                Inst::Start { multiline } => {
                    let ok = pos == 0 || *multiline && is_line_terminator(self.text[pos - 1]);
                    pc += 1;
                    ok
                }
                Inst::End { multiline } => {
                    let ok = pos == self.text.len() || *multiline && is_line_terminator(self.text[pos]);
                    pc += 1;
                    ok
                }
                Inst::WordBoundary(yes) => {
                    let before = pos > 0 && self.word_at(pos - 1);
                    let after = self.word_at(pos);
                    pc += 1;
                    (before != after) == *yes
                }
                Inst::Split(first, second) => {
                    undo.push(Undo::Branch { pc: *second, pos });
                    pc = *first;
                    true
                }
                Inst::Jmp(target) => {
                    pc = *target;
                    true
                }
                Inst::Save(slot) => {
                    let slot = *slot;
                    self.set_slot(&mut undo, slot, Some(pos));
                    pc += 1;
                    true
                }
                Inst::ClearCaptures(from, to) => {
                    for slot in *from..*to {
                        if self.slots[slot].is_some() {
                            self.set_slot(&mut undo, slot, None);
                        }
                    }
                    pc += 1;
                    true
                }
                Inst::Backref { groups, ignore_case } => match self.backref(*groups, *ignore_case, pos) {
                    Some(end) => {
                        pos = end;
                        pc += 1;
                        true
                    }
                    None => false,
                },
                Inst::Look { behind, negate, end } => {
                    let (behind, negate, end) = (*behind, *negate, *end);
                    let saved = self.slots.clone();
                    let found = if behind {
                        (0..=pos).rev().any(|start| self.run(pc + 1, start, Some(pos)).is_some())
                    } else {
                        self.run(pc + 1, pos, None).is_some()
                    };
                    if found != negate {
                        if negate {
                            self.slots = saved;
                        } else {
                            // Keep the lookaround's captures, undoably.
                            for (slot, old) in saved.into_iter().enumerate() {
                                if self.slots[slot] != old {
                                    undo.push(Undo::Slot { slot, old });
                                }
                            }
                        }
                        pc = end;
                        true
                    } else {
                        self.slots = saved;
                        false
                    }
                }
                Inst::Mark(register) => {
                    let register = *register;
                    undo.push(Undo::Register { register, old: self.registers[register] });
                    self.registers[register] = pos;
                    pc += 1;
                    true
                }
                Inst::Reset(register) => {
                    let register = *register;
                    undo.push(Undo::Register { register, old: self.registers[register] });
                    self.registers[register] = 0;
                    pc += 1;
                    true
                }
                Inst::Loop { counter, min, max, greedy, exit } => {
                    let count = self.registers[*counter as usize];
                    let exit = *exit as usize;
                    if count < *min as usize {
                        pc += 1;
                    } else if count >= *max as usize {
                        pc = exit;
                    } else if *greedy {
                        undo.push(Undo::Branch { pc: exit, pos });
                        pc += 1;
                    } else {
                        undo.push(Undo::Branch { pc: pc + 1, pos });
                        pc = exit;
                    }
                    true
                }
                Inst::Enter { counter } => {
                    let (counter, mark) = (*counter as usize, *counter as usize + 1);
                    undo.push(Undo::Register { register: mark, old: self.registers[mark] });
                    undo.push(Undo::Register { register: counter, old: self.registers[counter] });
                    self.registers[mark] = pos;
                    self.registers[counter] += 1;
                    pc += 1;
                    true
                }
                Inst::LoopEnd { counter, min, head } => {
                    let counter = *counter as usize;
                    if self.registers[counter] > *min as usize && self.registers[counter + 1] == pos {
                        false
                    } else {
                        pc = *head as usize;
                        true
                    }
                }
                Inst::Progress(register) => {
                    pc += 1;
                    self.registers[*register] != pos
                }
                Inst::Match => {
                    if end_at.is_none_or(|end| end == pos) {
                        return Some(pos);
                    }
                    false
                }
            };
            if ok {
                continue;
            }
            // Backtrack: undo state changes until a branch to resume.
            loop {
                match undo.pop() {
                    None => return None,
                    Some(Undo::Slot { slot, old }) => self.slots[slot] = old,
                    Some(Undo::Register { register, old }) => self.registers[register] = old,
                    Some(Undo::Branch { pc: next, pos: at }) => {
                        pc = next;
                        pos = at;
                        break;
                    }
                }
            }
        }
    }
}

impl Regex {
    pub fn new(pattern: &str, flags: &str) -> Result<Self, String> {
        crate::frontend::regexp_syntax::check(pattern, flags)?;
        let flags = Flags::parse(flags)?;
        let chars: Vec<char> = pattern.chars().collect();
        let (total_groups, _) = count_groups(&chars);
        let mut parser = Parser { chars: &chars, pos: 0, flags, groups: 0, names: Vec::new(), total_groups, open: 0 };
        let tree = parser.disjunction()?;
        if parser.pos < chars.len() {
            return Err(syntax(if chars[parser.pos] == ')' { "Unmatched ')'" } else { "unexpected character" }));
        }
        let mut compiler = Compiler { flags, shared: Vec::new(), program: Vec::new(), classes: Vec::new(), registers: 0 };
        compiler.compile(&tree, &parser.names)?;
        compiler.emit(Inst::Match)?;
        let starts = starting_chars(&compiler.program);
        Ok(Self {
            starts,
            shared: compiler.shared,
            program: compiler.program,
            classes: compiler.classes,
            registers: compiler.registers,
            groups: parser.groups,
            names: parser.names,
            flags,
        })
    }

    /// The first match starting at or after `start` (exactly at `start`
    /// when sticky), as capture spans.
    pub fn exec_at(&self, text: &[char], start: usize) -> Option<Captures> {
        self.find(text, start, self.flags.sticky)
    }

    /// The first match starting at or after `start`, whatever the sticky flag says.
    pub fn search_from(&self, text: &[char], start: usize) -> Option<Captures> {
        self.find(text, start, false)
    }

    fn find(&self, text: &[char], start: usize, sticky: bool) -> Option<Captures> {
        let mut run = Run { regex: self, text, slots: vec![None; (self.groups + 1) * 2], registers: vec![usize::MAX; self.registers], steps: 0 };
        let last = if sticky { start } else { text.len() };
        let first = self.program.iter().find(|inst| !matches!(inst, Inst::Save(_)));
        let first_class = match first {
            Some(Inst::Class { index, ignore_case }) => Some((&self.classes[*index], *ignore_case)),
            _ => None,
        };
        let mut at = start;
        while at <= last && at <= text.len() {
            if let Some(starts) = &self.starts {
                if !text.get(at).is_some_and(|c| starts.iter().any(|(start, folded)| if *folded { *start == fold(*c) } else { start == c })) {
                    at += 1;
                    continue;
                }
            }
            if let Some((class, ignore_case)) = first_class
                && !text.get(at).is_some_and(|c| class.matches(*c, ignore_case))
            {
                at += 1;
                continue;
            }
            run.slots.iter_mut().for_each(|slot| *slot = None);
            if let Some(end) = run.run(0, at, None) {
                let mut captures = Vec::with_capacity(self.groups + 1);
                captures.push(Some((at, end)));
                for group in 1..=self.groups {
                    captures.push(match (run.slots[group * 2], run.slots[group * 2 + 1]) {
                        (Some(s), Some(e)) if s <= e => Some((s, e)),
                        _ => None,
                    });
                }
                return Some(captures);
            }
            if run.steps > STEP_LIMIT {
                return None;
            }
            at += 1;
        }
        None
    }
}

thread_local! {
    static CACHE: RefCell<HashMap<(String, String), Rc<Regex>>> = RefCell::new(HashMap::default());
}

/// The compiled form of `pattern` with `flags`, shared between uses.
pub fn compile(pattern: &str, flags: &str) -> Result<Rc<Regex>, String> {
    let key = (pattern.to_string(), flags.to_string());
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

/// The group a name stands for: of those sharing it, the one that took part.
pub(crate) fn named_index(names: &[(String, usize)], name: &str, captures: &Captures) -> Option<usize> {
    let mut sharing = names.iter().filter(|(n, _)| n == name).map(|(_, i)| *i);
    let first = sharing.next()?;
    Some(std::iter::once(first).chain(sharing).find(|i| captures[*i].is_some()).unwrap_or(first))
}

/// Names in order of first appearance, each with the group that took part.
pub(crate) fn named_groups<'a>(names: &'a [(String, usize)], captures: &Captures) -> Vec<(&'a str, usize)> {
    let mut out: Vec<(&str, usize)> = Vec::new();
    for (name, _) in names {
        if !out.iter().any(|(seen, _)| seen == name) {
            out.push((name, named_index(names, name, captures).unwrap_or(0)));
        }
    }
    out
}

/// Expands a replacement template (`$&`, `$1`, `$<name>`, `` $` ``, `$'`, `$$`).
pub fn expand_replacement(template: &str, text: &[char], captures: &Captures, names: &[(String, usize)]) -> String {
    let template: Vec<char> = template.chars().collect();
    let (start, end) = captures[0].unwrap_or((0, 0));
    let slice = |span: Option<(usize, usize)>| span.map(|(s, e)| text[s..e].iter().collect::<String>()).unwrap_or_default();
    let groups = captures.len() - 1;
    let mut out = String::new();
    let mut i = 0;
    while i < template.len() {
        let c = template[i];
        if c != '$' || i + 1 >= template.len() {
            out.push(c);
            i += 1;
            continue;
        }
        let next = template[i + 1];
        match next {
            '$' => {
                out.push('$');
                i += 2;
            }
            '&' => {
                out.push_str(&slice(Some((start, end))));
                i += 2;
            }
            '`' => {
                out.extend(&text[..start]);
                i += 2;
            }
            '\'' => {
                out.extend(&text[end..]);
                i += 2;
            }
            '0'..='9' => {
                let one = next.to_digit(10).unwrap_or(0) as usize;
                let two = template.get(i + 2).and_then(|d| d.to_digit(10)).map(|d| one * 10 + d as usize);
                if let Some(two) = two
                    && two >= 1
                    && two <= groups
                {
                    out.push_str(&slice(captures[two]));
                    i += 3;
                } else if one >= 1 && one <= groups {
                    out.push_str(&slice(captures[one]));
                    i += 2;
                } else {
                    out.push('$');
                    i += 1;
                }
            }
            '<' if !names.is_empty() => match template[i + 2..].iter().position(|c| *c == '>') {
                Some(close) => {
                    let name: String = template[i + 2..i + 2 + close].iter().collect();
                    if let Some(index) = named_index(names, &name, captures) {
                        out.push_str(&slice(captures[index]));
                    }
                    i += close + 3;
                }
                None => {
                    out.push('$');
                    i += 1;
                }
            },
            _ => {
                out.push('$');
                i += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(pattern: &str, flags: &str, text: &str) -> Option<Vec<Option<String>>> {
        let chars: Vec<char> = text.chars().collect();
        let regex = Regex::new(pattern, flags).unwrap();
        regex.exec_at(&chars, 0).map(|caps| caps.into_iter().map(|span| span.map(|(s, e)| chars[s..e].iter().collect())).collect())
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
        assert!(Regex::new("b{9007199254740991}", "u").is_ok());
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
        assert!(compile(r"\p{Foo}", "u").is_err());
        assert!(compile(r"\p{Lu}", "").is_ok());
    }

    #[test]
    fn invalid_patterns_are_errors() {
        assert!(Regex::new("(", "").is_err());
        assert!(Regex::new("a**", "").is_err());
        assert!(Regex::new("[b-a]", "").is_err());
        assert!(Regex::new("a", "gg").is_err());
        assert!(Regex::new(r"\p{Nope}", "u").is_err());
    }

    #[test]
    fn catastrophic_patterns_give_up() {
        let text = "a".repeat(40) + "!";
        assert!(whole("(a+)+$", "", &text).is_none());
    }

    #[test]
    fn replacement_templates_expand() {
        let chars: Vec<char> = "John Smith".chars().collect();
        let regex = Regex::new(r"(?<first>\w+)\s(\w+)", "").unwrap();
        let caps = regex.exec_at(&chars, 0).unwrap();
        assert_eq!(expand_replacement("$2, $<first> [$&] $$", &chars, &caps, &regex.names), "Smith, John [John Smith] $");
    }
}
