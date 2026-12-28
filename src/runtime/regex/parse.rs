//! Reads a pattern into a tree, and judges it: what a pattern may say, with Annex B's additions
//! for patterns without the `u` and `v` flags. The pattern is a list of UTF-16 units, or with
//! `u` and `v` of code points (a lone surrogate being its own).
use super::data;
use super::set::{self, LAST, Ranges};
use super::{DEEPEST_GROUP, Flags};
use crate::frontend::Lexer;

pub(super) type Parsed<T = ()> = Result<T, String>;

#[derive(Clone, Debug)]
pub(super) struct Class {
    pub set: Ranges,
    /// Strings of other than one character a `v` class matches, longest first.
    pub strings: Vec<Vec<u32>>,
    pub negated: bool,
    /// Whether `set` already has every case variant of its members (`v` classes do).
    pub closed: bool,
}

#[derive(Clone, Debug)]
pub(super) enum Node {
    Empty,
    Char(u32),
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

pub(super) struct Tree {
    pub node: Node,
    pub groups: usize,
    pub names: Vec<(String, usize)>,
}

fn fail<T>(message: &str) -> Parsed<T> {
    Err(format!("Invalid regular expression: {message}"))
}

pub(super) fn parse(source: &[u32], flags: Flags) -> Parsed<Tree> {
    let (total_groups, has_names) = count_groups(source);
    let mut parser = Parser {
        src: source,
        at: 0,
        flags,
        unicode: flags.unicode,
        sets: flags.unicode_sets,
        named: flags.unicode || has_names,
        total_groups,
        groups: 0,
        names: Vec::new(),
        references: Vec::new(),
        open: 0,
    };
    let mut scope = Vec::new();
    let node = parser.disjunction(&mut scope)?;
    if parser.at < source.len() {
        return fail("Unmatched ')'");
    }
    for reference in &parser.references {
        if !parser.names.iter().any(|(name, _)| name == reference) {
            return fail("Invalid named reference");
        }
    }
    Ok(Tree { node, groups: parser.groups, names: parser.names })
}

fn count_groups(src: &[u32]) -> (usize, bool) {
    let (mut count, mut named, mut at, mut in_class) = (0, false, 0, false);
    let is = |at: usize, c: char| src.get(at) == Some(&(c as u32));
    while at < src.len() {
        match char::from_u32(src[at]).unwrap_or('\0') {
            '\\' => at += 1,
            '[' => in_class = true,
            ']' => in_class = false,
            '(' if !in_class => {
                if !is(at + 1, '?') {
                    count += 1;
                } else if is(at + 2, '<') && !is(at + 3, '=') && !is(at + 3, '!') {
                    count += 1;
                    named = true;
                }
            }
            _ => {}
        }
        at += 1;
    }
    (count, named)
}

struct Parser<'a> {
    src: &'a [u32],
    at: usize,
    /// The flags in force here: modifiers change them inside a group.
    flags: Flags,
    unicode: bool,
    sets: bool,
    named: bool,
    total_groups: usize,
    groups: usize,
    names: Vec<(String, usize)>,
    references: Vec<String>,
    /// The groups and classes open here.
    open: usize,
}

/// What an atom inside a class stands for.
enum Member {
    Character(u32),
    Set(Value),
}

/// A set of strings of one character each, and others.
#[derive(Clone, Default)]
struct Value {
    set: Ranges,
    strings: Vec<Vec<u32>>,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u32> {
        self.src.get(self.at).copied()
    }

    /// The character at the cursor, where a lone surrogate is U+FFFD: only the end is `None`.
    fn peek_char(&self) -> Option<char> {
        self.peek().map(|code| char::from_u32(code).unwrap_or('\u{FFFD}'))
    }

    fn peek_at(&self, ahead: usize) -> Option<u32> {
        self.src.get(self.at + ahead).copied()
    }

    fn is(&self, ahead: usize, c: char) -> bool {
        self.peek_at(ahead) == Some(c as u32)
    }

    fn eat(&mut self, c: char) -> bool {
        if self.is(0, c) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn looking_at(&self, text: &str) -> bool {
        text.chars().enumerate().all(|(i, c)| self.is(i, c))
    }

    fn universe(&self) -> u32 {
        if self.unicode { LAST } else { 0xFFFF }
    }

    fn disjunction(&mut self, scope: &mut Vec<String>) -> Parsed<Node> {
        let base = scope.clone();
        let mut all = base.clone();
        let mut alternatives = Vec::new();
        loop {
            let mut path = base.clone();
            alternatives.push(self.alternative(&mut path)?);
            for name in path {
                if !all.contains(&name) {
                    all.push(name);
                }
            }
            if !self.eat('|') {
                break;
            }
        }
        *scope = all;
        Ok(if alternatives.len() == 1 { alternatives.pop().unwrap_or(Node::Empty) } else { Node::Alt(alternatives) })
    }

    fn alternative(&mut self, path: &mut Vec<String>) -> Parsed<Node> {
        let mut terms = Vec::new();
        while !matches!(self.peek_char(), None | Some('|' | ')')) {
            terms.push(self.term(path)?);
        }
        Ok(match terms.len() {
            0 => Node::Empty,
            1 => terms.pop().unwrap_or(Node::Empty),
            _ => Node::Concat(terms),
        })
    }

    fn term(&mut self, path: &mut Vec<String>) -> Parsed<Node> {
        let Some(code) = self.peek() else { return Ok(Node::Empty) };
        let c = char::from_u32(code).unwrap_or('\0');
        let atom = match c {
            '^' => {
                self.at += 1;
                return Ok(Node::Start);
            }
            '$' => {
                self.at += 1;
                return Ok(Node::End);
            }
            '(' => return self.group(path),
            '.' => {
                self.at += 1;
                Node::Any
            }
            '[' => {
                self.at += 1;
                self.class()?
            }
            '*' | '+' | '?' => return fail("Nothing to repeat"),
            '{' => {
                if self.unicode || self.braced_quantifier().is_some() {
                    return fail(if self.unicode { "Lone quantifier brackets" } else { "Nothing to repeat" });
                }
                self.at += 1;
                Node::Char(code)
            }
            '}' | ']' if self.unicode => return fail("Lone quantifier brackets"),
            '\\' => {
                self.at += 1;
                if self.is(0, 'b') || self.is(0, 'B') {
                    let yes = self.is(0, 'b');
                    self.at += 1;
                    return Ok(Node::WordBoundary(yes));
                }
                self.atom_escape()?
            }
            _ => {
                self.at += 1;
                Node::Char(code)
            }
        };
        self.quantifier(atom)
    }

    /// `{n}`, `{n,}` or `{n,m}` at the cursor, as its bounds and length, without moving.
    fn braced_quantifier(&self) -> Option<(u64, Option<u64>, usize)> {
        let mut ahead = 1;
        let number = |ahead: &mut usize| {
            let start = *ahead;
            let mut value = 0u64;
            while let Some(digit) = self.peek_at(*ahead).and_then(char::from_u32).and_then(|c| c.to_digit(10)) {
                value = value.saturating_mul(10).saturating_add(u64::from(digit));
                *ahead += 1;
            }
            (*ahead > start).then_some(value)
        };
        let low = number(&mut ahead)?;
        let high = if self.is(ahead, ',') {
            ahead += 1;
            number(&mut ahead)
        } else {
            Some(low)
        };
        self.is(ahead, '}').then_some((low, high, ahead + 1))
    }

    fn quantifier(&mut self, atom: Node) -> Parsed<Node> {
        let (min, max) = match self.peek_char() {
            Some('*') => {
                self.at += 1;
                (0, None)
            }
            Some('+') => {
                self.at += 1;
                (1, None)
            }
            Some('?') => {
                self.at += 1;
                (0, Some(1))
            }
            Some('{') => {
                let Some((low, high, length)) = self.braced_quantifier() else { return Ok(atom) };
                if high.is_some_and(|high| high < low) {
                    return fail("numbers out of order in {} quantifier");
                }
                self.at += length;
                (low.min(u64::from(u32::MAX)) as u32, high.map(|high| high.min(u64::from(u32::MAX)) as u32))
            }
            _ => return Ok(atom),
        };
        let greedy = !self.eat('?');
        if let Node::Look { behind, .. } = &atom
            && (*behind || self.unicode)
        {
            return fail("Invalid quantifier on an assertion");
        }
        Ok(Node::Repeat { node: Box::new(atom), min, max, greedy })
    }

    /// One more group or class opens, unless too many are.
    fn enter(&mut self) -> Parsed {
        if self.open >= DEEPEST_GROUP {
            return fail("Groups nest too deeply");
        }
        self.open += 1;
        Ok(())
    }

    fn group(&mut self, path: &mut Vec<String>) -> Parsed<Node> {
        self.enter()?;
        self.at += 1;
        let mut scoped = None;
        let kind = if self.eat('?') {
            match self.peek_char() {
                Some(c @ ('=' | '!')) => {
                    self.at += 1;
                    Kind::Look { behind: false, negate: c == '!' }
                }
                Some('<') if self.is(1, '=') || self.is(1, '!') => {
                    let negate = self.is(1, '!');
                    self.at += 2;
                    Kind::Look { behind: true, negate }
                }
                Some('<') => {
                    self.at += 1;
                    let name = self.group_name()?;
                    if path.contains(&name) {
                        return fail("Duplicate capture group name");
                    }
                    path.push(name.clone());
                    self.groups += 1;
                    self.names.push((name, self.groups));
                    Kind::Capture(self.groups)
                }
                Some(':') => {
                    self.at += 1;
                    Kind::Plain
                }
                Some('i' | 'm' | 's' | '-') => {
                    scoped = Some(self.modifiers()?);
                    Kind::Plain
                }
                _ => return fail("Invalid group"),
            }
        } else {
            self.groups += 1;
            Kind::Capture(self.groups)
        };
        let outer = self.flags;
        if let Some(flags) = scoped {
            self.flags = flags;
        }
        let inner = self.disjunction(path);
        self.flags = outer;
        let inner = inner?;
        if !self.eat(')') {
            return fail("Unterminated group");
        }
        self.open -= 1;
        let node = match (kind, scoped) {
            (Kind::Look { behind, negate }, _) => Node::Look { behind, negate, node: Box::new(inner) },
            (Kind::Capture(index), _) => Node::Group(Box::new(inner), Some(index)),
            (Kind::Plain, Some(flags)) => Node::Scoped(flags, Box::new(inner)),
            (Kind::Plain, None) => Node::Group(Box::new(inner), None),
        };
        self.quantifier(node)
    }

    /// The flags a modifier group sets, after its `?` up to its `:`.
    fn modifiers(&mut self) -> Parsed<Flags> {
        let (mut add, mut remove, mut removing) = (String::new(), String::new(), false);
        loop {
            match self.peek_char() {
                Some(c @ ('i' | 'm' | 's')) => {
                    let list = if removing { &mut remove } else { &mut add };
                    if list.contains(c) {
                        return fail("Repeated flag in group modifiers");
                    }
                    list.push(c);
                }
                Some('-') if !removing => removing = true,
                Some(':') => break,
                _ => return fail("Invalid group"),
            }
            self.at += 1;
        }
        self.at += 1;
        if add.chars().any(|c| remove.contains(c)) || (removing && add.is_empty() && remove.is_empty()) {
            return fail("Invalid group modifiers");
        }
        let mut flags = self.flags;
        for (list, on) in [(&add, true), (&remove, false)] {
            for c in list.chars() {
                match c {
                    'i' => flags.ignore_case = on,
                    'm' => flags.multiline = on,
                    _ => flags.dot_all = on,
                }
            }
        }
        Ok(flags)
    }

    fn group_name(&mut self) -> Parsed<String> {
        let mut name = String::new();
        loop {
            let Some(unit) = self.peek() else { return fail("Invalid capture group name") };
            self.at += 1;
            let code = match char::from_u32(unit) {
                Some('>') if !name.is_empty() => return Ok(name),
                Some('\\') => {
                    if !self.eat('u') {
                        return fail("Invalid capture group name");
                    }
                    self.unicode_escape(true)?
                }
                _ if (0xD800..0xDC00).contains(&unit) && self.peek().is_some_and(|low| (0xDC00..0xE000).contains(&low)) => {
                    let low = self.peek().unwrap_or(0);
                    self.at += 1;
                    0x10000 + ((unit - 0xD800) << 10) + (low - 0xDC00)
                }
                _ => unit,
            };
            let Some(c) = char::from_u32(code) else { return fail("Invalid capture group name") };
            let allowed = if name.is_empty() { Lexer::is_identifier_start(c) } else { Lexer::is_identifier_part(c) };
            if !allowed {
                return fail("Invalid capture group name");
            }
            name.push(c);
        }
    }

    fn hex_digits(&mut self, count: usize) -> Option<u32> {
        let mut value = 0;
        for ahead in 0..count {
            value = value * 16 + char::from_u32(self.peek_at(ahead)?)?.to_digit(16)?;
        }
        self.at += count;
        Some(value)
    }

    /// After `\u`: `XXXX`, which pairs with a following trail with `u` and `v`, or `{X...}` when
    /// `braces` allows it.
    fn unicode_escape(&mut self, braces: bool) -> Parsed<u32> {
        if braces && self.is(0, '{') {
            self.at += 1;
            let start = self.at;
            let mut value = 0u32;
            while let Some(digit) = self.peek_char().and_then(|c| c.to_digit(16)) {
                value = value.saturating_mul(16).saturating_add(digit);
                self.at += 1;
            }
            if self.at == start || !self.eat('}') || value > LAST {
                return fail("Invalid Unicode escape");
            }
            return Ok(value);
        }
        let Some(unit) = self.hex_digits(4) else { return fail("Invalid Unicode escape") };
        if braces && (0xD800..0xDC00).contains(&unit) && self.is(0, '\\') && self.is(1, 'u') {
            let before = self.at;
            self.at += 2;
            match self.hex_digits(4) {
                Some(trail @ 0xDC00..=0xDFFF) => return Ok(0x10000 + ((unit - 0xD800) << 10) + (trail - 0xDC00)),
                _ => self.at = before,
            }
        }
        Ok(unit)
    }

    fn atom_escape(&mut self) -> Parsed<Node> {
        let Some(code) = self.peek() else { return fail("\\ at end of pattern") };
        let c = char::from_u32(code).unwrap_or('\0');
        match c {
            '1'..='9' => {
                let start = self.at;
                let mut value = 0usize;
                while let Some(digit) = self.peek_char().and_then(|c| c.to_digit(10)) {
                    value = value.saturating_mul(10).saturating_add(digit as usize);
                    self.at += 1;
                }
                if value <= self.total_groups {
                    return Ok(Node::Backref(value));
                }
                if self.unicode {
                    return fail("Invalid escape");
                }
                self.at = start;
                if c >= '8' {
                    self.at += 1;
                    return Ok(Node::Char(code));
                }
                Ok(Node::Char(self.legacy_octal()))
            }
            'k' if self.named => {
                self.at += 1;
                if !self.eat('<') {
                    return fail("Invalid named reference");
                }
                let name = self.group_name()?;
                self.references.push(name.clone());
                Ok(Node::NamedBackref(name))
            }
            'd' | 'D' | 's' | 'S' | 'w' | 'W' => {
                self.at += 1;
                Ok(self.class_escape_node(c))
            }
            'p' | 'P' if self.unicode => {
                self.at += 1;
                let value = self.property(c == 'P')?;
                Ok(self.value_node(value))
            }
            _ => self.character_escape(false).map(Node::Char),
        }
    }

    fn class_escape_node(&mut self, c: char) -> Node {
        let set = self.class_escape_set(c);
        Node::Class(Class { set, strings: Vec::new(), negated: false, closed: false })
    }

    fn value_node(&self, value: Value) -> Node {
        Node::Class(Class { set: value.set, strings: value.strings, negated: false, closed: self.sets && self.flags.ignore_case })
    }

    /// The characters `\d`, `\s`, `\w` and their capitals stand for.
    fn class_escape_set(&self, c: char) -> Ranges {
        let base: Ranges = match c.to_ascii_lowercase() {
            'd' => vec![(0x30, 0x39)],
            's' => vec![(9, 13), (0x20, 0x20), (0xA0, 0xA0), (0x1680, 0x1680), (0x2000, 0x200A), (0x2028, 0x2029), (0x202F, 0x202F), (0x205F, 0x205F), (0x3000, 0x3000), (0xFEFF, 0xFEFF)],
            _ => super::word_set(self.unicode && self.flags.ignore_case),
        };
        let set = if c.is_ascii_uppercase() { set::complement(&base, self.universe()) } else { base };
        if self.sets && self.flags.ignore_case { set::close(&set, true) } else { set }
    }

    fn legacy_octal(&mut self) -> u32 {
        let first = self.peek_char().and_then(|c| c.to_digit(8)).unwrap_or(0);
        self.at += 1;
        let mut value = first;
        let more = if first <= 3 { 2 } else { 1 };
        for _ in 0..more {
            match self.peek_char().and_then(|c| c.to_digit(8)) {
                Some(digit) => {
                    value = value * 8 + digit;
                    self.at += 1;
                }
                None => break,
            }
        }
        value
    }

    /// After `\p` or `\P`: the braced property.
    fn property(&mut self, negated: bool) -> Parsed<Value> {
        if !self.eat('{') {
            return fail("Invalid property name");
        }
        let start = self.at;
        while self.peek().is_some_and(|c| c != '}' as u32) {
            self.at += 1;
        }
        let text: String = self.src[start..self.at].iter().filter_map(|&c| char::from_u32(c)).collect();
        if !self.eat('}') {
            return fail("Invalid property name");
        }
        if self.sets && data::STRING_PROPERTIES.contains(&text.as_str()) {
            if negated {
                return fail("Invalid property name");
            }
            let (set, mut strings) = data::string_property(&text).unwrap_or_default();
            if self.flags.ignore_case {
                return Ok(self.fold_value(Value { set, strings }));
            }
            strings.sort_by_key(|string| std::cmp::Reverse(string.len()));
            return Ok(Value { set, strings });
        }
        let (name, value) = match text.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (text.as_str(), None),
        };
        let Some(set) = data::property(name, value) else { return fail("Invalid property name") };
        let set = if self.sets && self.flags.ignore_case { set::close(&set, true) } else { set };
        let set = if negated { set::complement(&set, self.universe()) } else { set };
        Ok(Value { set, strings: Vec::new() })
    }

    /// A character escape after the backslash; its code point.
    fn character_escape(&mut self, in_class: bool) -> Parsed<u32> {
        let Some(code) = self.peek() else { return fail("\\ at end of pattern") };
        let c = char::from_u32(code).unwrap_or('\0');
        self.at += 1;
        Ok(match c {
            'f' => 0x0C,
            'n' => 0x0A,
            'r' => 0x0D,
            't' => 0x09,
            'v' => 0x0B,
            'c' => match self.peek_char() {
                Some(letter) if letter.is_ascii_alphabetic() => {
                    self.at += 1;
                    letter as u32 % 32
                }
                Some(other) if !self.unicode && in_class && (other.is_ascii_digit() || other == '_') => {
                    self.at += 1;
                    other as u32 % 32
                }
                _ if self.unicode => return fail("Invalid unicode escape"),
                _ => {
                    self.at -= 1;
                    '\\' as u32
                }
            },
            '0' if !self.peek_char().is_some_and(|d| d.is_ascii_digit()) => 0,
            '0'..='7' if !self.unicode => {
                self.at -= 1;
                self.legacy_octal()
            }
            '0'..='9' if self.unicode => return fail("Invalid decimal escape"),
            'x' => match self.hex_digits(2) {
                Some(value) => value,
                None if self.unicode => return fail("Invalid escape"),
                None => 'x' as u32,
            },
            'u' => {
                let before = self.at;
                match self.unicode_escape(self.unicode) {
                    Ok(value) => value,
                    Err(error) if self.unicode => return Err(error),
                    Err(_) => {
                        self.at = before;
                        'u' as u32
                    }
                }
            }
            c if self.unicode => {
                if "^$\\.*+?()[]{}|/".contains(c) || (in_class && c == '-') {
                    c as u32
                } else {
                    return fail("Invalid escape");
                }
            }
            'k' if self.named => return fail("Invalid named reference"),
            _ => code,
        })
    }

    /// After `[`.
    fn class(&mut self) -> Parsed<Node> {
        self.enter()?;
        let negated = self.eat('^');
        let class = if self.sets {
            let value = self.class_set()?;
            if negated && !value.strings.is_empty() {
                return fail("Negated character class may contain strings");
            }
            let set = if negated { set::complement(&value.set, self.universe()) } else { value.set };
            Class { set, strings: value.strings, negated: false, closed: self.flags.ignore_case }
        } else {
            Class { set: self.class_ranges()?, strings: Vec::new(), negated, closed: false }
        };
        self.open -= 1;
        Ok(Node::Class(class))
    }

    fn class_ranges(&mut self) -> Parsed<Ranges> {
        let mut set = Ranges::new();
        loop {
            match self.peek_char() {
                None => return fail("Unterminated character class"),
                Some(']') => {
                    self.at += 1;
                    return Ok(set::normalize(set));
                }
                _ => {}
            }
            let first = self.class_atom()?;
            if self.is(0, '-') && self.peek_at(1).is_some_and(|c| c != ']' as u32) {
                self.at += 1;
                let second = self.class_atom()?;
                match (first, second) {
                    (Member::Character(low), Member::Character(high)) if low > high => return fail("Range out of order in character class"),
                    (Member::Character(low), Member::Character(high)) => set.push((low, high)),
                    (first, second) => {
                        if self.unicode {
                            return fail("Invalid character class");
                        }
                        for member in [first, second] {
                            match member {
                                Member::Character(c) => set.push((c, c)),
                                Member::Set(value) => set.extend(value.set),
                            }
                        }
                        set.push(('-' as u32, '-' as u32));
                    }
                }
            } else {
                match first {
                    Member::Character(c) => set.push((c, c)),
                    Member::Set(value) => set.extend(value.set),
                }
            }
        }
    }

    fn class_atom(&mut self) -> Parsed<Member> {
        let Some(code) = self.peek() else { return fail("Unterminated character class") };
        self.at += 1;
        if code != '\\' as u32 {
            return Ok(Member::Character(code));
        }
        let Some(escaped) = self.peek_char() else { return fail("\\ at end of pattern") };
        match escaped {
            'b' => {
                self.at += 1;
                Ok(Member::Character(8))
            }
            'B' if self.unicode => fail("Invalid escape"),
            'd' | 'D' | 's' | 'S' | 'w' | 'W' => {
                self.at += 1;
                Ok(Member::Set(Value { set: self.class_escape_set(escaped), strings: Vec::new() }))
            }
            'p' | 'P' if self.unicode => {
                self.at += 1;
                self.property(escaped == 'P').map(Member::Set)
            }
            '8' | '9' if !self.unicode => {
                self.at += 1;
                Ok(Member::Character(escaped as u32))
            }
            _ => self.character_escape(true).map(Member::Character),
        }
    }

    /// With `i` and `v`, what a set matches is what its members fold to.
    fn fold_value(&self, value: Value) -> Value {
        let folds = data::folds();
        let mut strings: Vec<Vec<u32>> = value.strings.into_iter().map(|string| string.into_iter().map(|c| folds.canonical(c, true)).collect()).collect();
        strings.sort_by_key(|string| std::cmp::Reverse(string.len()));
        strings.dedup();
        Value { set: set::close(&value.set, true), strings }
    }

    /// The members of a `v` class after its `[` and `^`, up to its `]`.
    fn class_set(&mut self) -> Parsed<Value> {
        if self.eat(']') {
            return Ok(Value::default());
        }
        let first = self.set_operand()?;
        if self.looking_at("&&") || self.looking_at("--") {
            let intersecting = self.is(0, '&');
            let mut result = self.member_value(first)?;
            while self.looking_at(if intersecting { "&&" } else { "--" }) {
                self.at += 2;
                if intersecting && self.is(0, '&') {
                    return fail("Invalid set operation in character class");
                }
                let operand = self.set_operand()?;
                let operand = self.member_value(operand)?;
                result = if intersecting {
                    Value { set: set::intersect(&result.set, &operand.set), strings: result.strings.into_iter().filter(|string| operand.strings.contains(string)).collect() }
                } else {
                    Value { set: set::subtract(&result.set, &operand.set), strings: result.strings.into_iter().filter(|string| !operand.strings.contains(string)).collect() }
                };
            }
            if !self.eat(']') {
                return fail("Invalid set operation in character class");
            }
            return Ok(result);
        }
        let mut result = Value::default();
        let mut operand = Some(first);
        loop {
            let member = operand.take().unwrap_or(Member::Set(Value::default()));
            let value = self.range_end(member)?;
            result.set = set::union(&result.set, &value.set);
            for string in value.strings {
                if !result.strings.contains(&string) {
                    result.strings.push(string);
                }
            }
            match self.peek_char() {
                None => return fail("Unterminated character class"),
                Some(']') => {
                    self.at += 1;
                    result.strings.sort_by_key(|string| std::cmp::Reverse(string.len()));
                    return Ok(result);
                }
                _ if self.looking_at("&&") || self.looking_at("--") => return fail("Invalid set operation in character class"),
                _ => {}
            }
            operand = Some(self.set_operand()?);
        }
    }

    fn member_value(&self, member: Member) -> Parsed<Value> {
        Ok(match member {
            Member::Character(c) => self.char_value(c),
            Member::Set(value) => value,
        })
    }

    fn char_value(&self, c: u32) -> Value {
        let set = if self.flags.ignore_case { set::close(&set::single(c), true) } else { set::single(c) };
        Value { set, strings: Vec::new() }
    }

    /// A range may start at a character operand: reads its end.
    fn range_end(&mut self, start: Member) -> Parsed<Value> {
        match start {
            Member::Character(low) if self.is(0, '-') && !self.looking_at("--") => {
                self.at += 1;
                match self.set_operand()? {
                    Member::Character(high) if low <= high => {
                        let set = vec![(low, high)];
                        Ok(Value { set: if self.flags.ignore_case { set::close(&set, true) } else { set }, strings: Vec::new() })
                    }
                    Member::Character(_) => fail("Range out of order in character class"),
                    Member::Set(_) => fail("Invalid character class"),
                }
            }
            member => self.member_value(member),
        }
    }

    fn set_operand(&mut self) -> Parsed<Member> {
        let Some(code) = self.peek() else { return fail("Unterminated character class") };
        let c = char::from_u32(code).unwrap_or('\0');
        self.at += 1;
        match c {
            '[' => {
                self.enter()?;
                let negated = self.eat('^');
                let value = self.class_set()?;
                self.open -= 1;
                if negated && !value.strings.is_empty() {
                    return fail("Negated character class may contain strings");
                }
                Ok(Member::Set(if negated { Value { set: set::complement(&value.set, LAST), strings: Vec::new() } } else { value }))
            }
            '\\' => self.set_escape(),
            '(' | ')' | '{' | '}' | '/' | '-' | '|' | ']' => fail("Invalid character in character class"),
            _ => {
                if self.peek() == Some(code) && "&!#$%*+,.:;<=>?@^`~".contains(c) {
                    return fail("Invalid set operation in character class");
                }
                Ok(Member::Character(code))
            }
        }
    }

    fn set_escape(&mut self) -> Parsed<Member> {
        let Some(c) = self.peek_char() else { return fail("\\ at end of pattern") };
        match c {
            'd' | 'D' | 's' | 'S' | 'w' | 'W' => {
                self.at += 1;
                Ok(Member::Set(Value { set: self.class_escape_set(c), strings: Vec::new() }))
            }
            'p' | 'P' => {
                self.at += 1;
                self.property(c == 'P').map(Member::Set)
            }
            'q' => {
                self.at += 1;
                self.string_disjunction().map(Member::Set)
            }
            'b' => {
                self.at += 1;
                Ok(Member::Character(8))
            }
            '&' | '-' | '!' | '#' | '%' | ',' | ':' | ';' | '<' | '=' | '>' | '@' | '`' | '~' => {
                self.at += 1;
                Ok(Member::Character(c as u32))
            }
            _ => self.character_escape(true).map(Member::Character),
        }
    }

    /// After `\q`: `{abc|d}`.
    fn string_disjunction(&mut self) -> Parsed<Value> {
        if !self.eat('{') {
            return fail("Invalid escape");
        }
        let mut result = Value::default();
        let mut current: Vec<u32> = Vec::new();
        loop {
            match self.peek_char() {
                None => return fail("Invalid escape"),
                Some(c @ ('}' | '|')) => {
                    self.at += 1;
                    let mut value = Value { set: Vec::new(), strings: Vec::new() };
                    match current.len() {
                        1 => value.set = set::single(current[0]),
                        _ => value.strings.push(std::mem::take(&mut current)),
                    }
                    let value = if self.flags.ignore_case { self.fold_value(value) } else { value };
                    result.set = set::union(&result.set, &value.set);
                    for string in value.strings {
                        if !result.strings.contains(&string) {
                            result.strings.push(string);
                        }
                    }
                    current.clear();
                    if c == '}' {
                        result.strings.sort_by_key(|string| std::cmp::Reverse(string.len()));
                        return Ok(result);
                    }
                }
                Some('[') => return fail("Invalid character in character class"),
                Some(_) => match self.set_operand()? {
                    Member::Character(c) => current.push(c),
                    Member::Set(_) => return fail("Invalid escape"),
                },
            }
        }
    }
}

enum Kind {
    Plain,
    Capture(usize),
    Look { behind: bool, negate: bool },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accepts(pattern: &str, flags: &str) -> bool {
        let flags = Flags::parse(flags).unwrap();
        parse(&super::super::source_of(&crate::runtime::js_str::JsStr::from(pattern), flags), flags).is_ok()
    }

    #[test]
    fn modifier_groups_take_each_flag_once() {
        for pattern in ["(?i:a)", "(?ims:a)", "(?-i:a)", "(?i-m:a)", "(?s-im:a)", "(?i-:a)"] {
            assert!(accepts(pattern, ""), "{pattern}");
        }
        for pattern in ["(?ii:a)", "(?i-i:a)", "(?-:a)", "(?I:a)", "(?g:a)", "(?u:a)", "(?i-mm:a)", "(?i--m:a)", "(?i", "(?-i"] {
            assert!(!accepts(pattern, ""), "{pattern}");
        }
    }

    #[test]
    fn braces_are_quantifiers_or_literals() {
        for (pattern, flags) in [("a{1}", ""), ("a{1,}", ""), ("a{1,2}?", "u"), ("{", ""), ("a{", ""), ("a{,5}", ""), ("}", ""), ("]", ""), ("x{1", "")] {
            assert!(accepts(pattern, flags), "{pattern} {flags}");
        }
        for (pattern, flags) in [("{1}", ""), ("{1,2}", ""), ("a{2,1}", ""), ("{", "u"), ("}", "u"), ("]", "u"), ("a**", ""), ("^*", ""), ("(?<=a)*", ""), ("(?=a)*", "u")] {
            assert!(!accepts(pattern, flags), "{pattern} {flags}");
        }
        assert!(accepts("(?=a)*", ""));
    }

    #[test]
    fn group_names_are_identifiers_and_unique_on_a_path() {
        for pattern in ["(?<a>x)", "(?<$_a1>x)", "(?<\\u0061>x)", "(?<\\u{61}>x)", "(?<a>x)|(?<a>y)", "(?<a>x)|(?<b>y)(?<a>z)", "(?:(?<a>x)|(?<a>y))(?<b>z)", "(?<a>x)\\k<a>", "(?<𝒜>x)"] {
            assert!(accepts(pattern, ""), "{pattern}");
        }
        for pattern in ["(?<1a>x)", "(?<>x)", "(?<a", "(?<a>x)(?<a>y)", "(?<a>x)(?<b>y)(?<a>z)", "(?<a-b>x)", "(?<a\\uD801>x)", "(?<a>x)\\k<b>", "(?<a>x)\\k", "(?<a>x)(?:\\k<a)"] {
            assert!(!accepts(pattern, ""), "{pattern}");
        }
        assert!(accepts("\\k<a>", "") && !accepts("\\k<a>", "u"));
        assert!(accepts("\\k", ""));
    }

    #[test]
    fn escapes_follow_the_unicode_mode() {
        for (pattern, flags) in [("\\a", ""), ("\\-", ""), ("\\c", ""), ("\\1", ""), ("\\8", ""), ("\\u{1}", ""), ("\\p{x}", ""), ("\\u{1F600}", "u"), ("\\p{L}", "u"), ("\\/", "u"), ("\\0", "u"), ("[\\-]", "u"), ("\\cA", "u")] {
            assert!(accepts(pattern, flags), "{pattern} {flags}");
        }
        for (pattern, flags) in [("\\a", "u"), ("\\-", "u"), ("\\c", "u"), ("\\1", "u"), ("\\00", "u"), ("\\u{110000}", "u"), ("\\p{Nope}", "u"), ("\\p{L", "u"), ("\\x1", "u"), ("[\\d-a]", "u"), ("[\\B]", "u"), ("\\P{RGI_Emoji}", "v")] {
            assert!(!accepts(pattern, flags), "{pattern} {flags}");
        }
    }

    #[test]
    fn classes_check_ranges_and_set_notation() {
        for (pattern, flags) in [("[a-z]", ""), ("[\\d-a]", ""), ("[]", ""), ("[^]", ""), ("[a&&b]", "v"), ("[a--b]", "v"), ("[\\q{abc|d}]", "v"), ("[[a-z]&&[aeiou]]", "v"), ("[\\p{RGI_Emoji}]", "v"), ("[a-z0-9\\d]", "v")] {
            assert!(accepts(pattern, flags), "{pattern} {flags}");
        }
        for (pattern, flags) in [("[z-a]", ""), ("[a", ""), ("[a&&b--c]", "v"), ("[a&&&b]", "v"), ("[(]", "v"), ("[a-\\d]", "v"), ("[^\\q{ab}]", "v"), ("[^\\p{RGI_Emoji}]", "v"), ("[a&&]", "v"), ("[&&a]", "v"), ("[a||b]", "v"), ("\\p{RGI_Emoji}", "u")] {
            assert!(!accepts(pattern, flags), "{pattern} {flags}");
        }
    }
}
