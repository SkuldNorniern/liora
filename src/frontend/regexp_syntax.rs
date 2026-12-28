//! The static semantics of regular expression patterns: what a pattern may say, with Annex B's
//! additions for patterns without the `u` and `v` flags. The engine matches; this only judges.

use super::lexer::Lexer;
use crate::runtime::builtins::regex_engine::DEEPEST_GROUP;
use crate::runtime::builtins::regex_unicode;

const STRING_PROPERTIES: [&str; 7] = [
    "Basic_Emoji",
    "Emoji_Keycap_Sequence",
    "RGI_Emoji_Modifier_Sequence",
    "RGI_Emoji_Flag_Sequence",
    "RGI_Emoji_Tag_Sequence",
    "RGI_Emoji_ZWJ_Sequence",
    "RGI_Emoji",
];

type Check<T = ()> = Result<T, String>;

fn fail<T>(message: &str) -> Check<T> {
    Err(format!("Invalid regular expression: {message}"))
}

/// Whether `flags` is a valid set of flags.
pub fn check_flags(flags: &str) -> Check {
    let mut seen = String::new();
    for flag in flags.chars() {
        if !"dgimsuvy".contains(flag) {
            return Err(format!("Invalid regular expression flags '{flag}'"));
        }
        if seen.contains(flag) {
            return Err(format!("Duplicate regular expression flag '{flag}'"));
        }
        seen.push(flag);
    }
    if seen.contains('u') && seen.contains('v') {
        return Err("Invalid regular expression flags: u and v cannot be combined".to_string());
    }
    Ok(())
}

/// Judges `pattern` under `flags`.
pub fn check(pattern: &str, flags: &str) -> Check {
    check_flags(flags)?;
    let chars: Vec<char> = pattern.chars().collect();
    let (total_groups, has_names) = count_groups(&chars);
    let sets = flags.contains('v');
    let unicode = sets || flags.contains('u');
    let mut checker = Checker { chars: &chars, at: 0, unicode, sets, named: unicode || has_names, total_groups, names: Vec::new(), references: Vec::new(), open: 0 };
    let mut scope = Vec::new();
    checker.disjunction(&mut scope)?;
    if checker.at < chars.len() {
        return fail("Unmatched ')'");
    }
    for reference in &checker.references {
        if !checker.names.contains(reference) {
            return fail("Invalid named reference");
        }
    }
    Ok(())
}

/// The number of capture groups and whether any is named.
fn count_groups(chars: &[char]) -> (usize, bool) {
    let (mut count, mut named, mut at, mut in_class) = (0, false, 0, false);
    while at < chars.len() {
        match chars[at] {
            '\\' => at += 1,
            '[' => in_class = true,
            ']' => in_class = false,
            '(' if !in_class => {
                if chars.get(at + 1) != Some(&'?') {
                    count += 1;
                } else if chars.get(at + 2) == Some(&'<') && !matches!(chars.get(at + 3), Some('=' | '!')) {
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

struct Checker<'a> {
    chars: &'a [char],
    at: usize,
    unicode: bool,
    sets: bool,
    named: bool,
    total_groups: usize,
    names: Vec<String>,
    references: Vec<String>,
    /// The groups and classes open here.
    open: usize,
}

/// What an atom inside a class stands for.
#[derive(Clone, Copy)]
enum Member {
    Character(u32),
    Set { strings: bool },
}

impl Checker<'_> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn peek_at(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.at + ahead).copied()
    }

    fn eat(&mut self, expected: char) -> bool {
        if self.peek() == Some(expected) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn looking_at(&self, text: &str) -> bool {
        text.chars().enumerate().all(|(i, c)| self.peek_at(i) == Some(c))
    }

    fn disjunction(&mut self, scope: &mut Vec<String>) -> Check {
        let base = scope.clone();
        let mut all = base.clone();
        loop {
            let mut path = base.clone();
            self.alternative(&mut path)?;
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
        Ok(())
    }

    fn alternative(&mut self, path: &mut Vec<String>) -> Check {
        while !matches!(self.peek(), None | Some('|' | ')')) {
            self.term(path)?;
        }
        Ok(())
    }

    fn term(&mut self, path: &mut Vec<String>) -> Check {
        let Some(c) = self.peek() else { return Ok(()) };
        let quantifiable = match c {
            '^' | '$' => {
                self.at += 1;
                false
            }
            '(' => return self.group(path),
            '.' => {
                self.at += 1;
                true
            }
            '[' => {
                self.at += 1;
                self.class()?;
                true
            }
            '*' | '+' | '?' => return fail("Nothing to repeat"),
            '{' => {
                if self.unicode || self.braced_quantifier().is_some() {
                    return fail(if self.unicode { "Lone quantifier brackets" } else { "Nothing to repeat" });
                }
                self.at += 1;
                true
            }
            '}' | ']' if self.unicode => return fail("Lone quantifier brackets"),
            '\\' => {
                self.at += 1;
                if matches!(self.peek(), Some('b' | 'B')) {
                    self.at += 1;
                    false
                } else {
                    self.atom_escape()?;
                    true
                }
            }
            _ => {
                self.at += 1;
                true
            }
        };
        if quantifiable { self.quantifier() } else { Ok(()) }
    }

    /// `{n}`, `{n,}` or `{n,m}` at the cursor, as its bounds and length, without moving.
    fn braced_quantifier(&self) -> Option<(u64, Option<u64>, usize)> {
        let mut ahead = 1;
        let mut number = |ahead: &mut usize| {
            let start = *ahead;
            let mut value = 0u64;
            while let Some(digit) = self.peek_at(*ahead).and_then(|c| c.to_digit(10)) {
                value = value.saturating_mul(10).saturating_add(u64::from(digit));
                *ahead += 1;
            }
            (*ahead > start).then_some(value)
        };
        let low = number(&mut ahead)?;
        let high = if self.peek_at(ahead) == Some(',') {
            ahead += 1;
            number(&mut ahead)
        } else {
            Some(low)
        };
        (self.peek_at(ahead) == Some('}')).then_some((low, high, ahead + 1))
    }

    fn quantifier(&mut self) -> Check {
        match self.peek() {
            Some('*' | '+' | '?') => self.at += 1,
            Some('{') => {
                let Some((low, high, length)) = self.braced_quantifier() else { return Ok(()) };
                if high.is_some_and(|high| high < low) {
                    return fail("numbers out of order in {} quantifier");
                }
                self.at += length;
            }
            _ => return Ok(()),
        }
        self.eat('?');
        Ok(())
    }

    /// One more group or class opens, unless too many are.
    fn enter(&mut self) -> Check {
        if self.open >= DEEPEST_GROUP {
            return fail("Groups nest too deeply");
        }
        self.open += 1;
        Ok(())
    }

    fn group(&mut self, path: &mut Vec<String>) -> Check {
        self.enter()?;
        self.at += 1;
        let mut quantifiable = true;
        if self.eat('?') {
            match self.peek() {
                Some('=' | '!') => {
                    self.at += 1;
                    quantifiable = !self.unicode;
                }
                Some('<') if matches!(self.peek_at(1), Some('=' | '!')) => {
                    self.at += 2;
                    quantifiable = false;
                }
                Some('<') => {
                    self.at += 1;
                    let name = self.group_name()?;
                    if path.contains(&name) {
                        return fail("Duplicate capture group name");
                    }
                    path.push(name.clone());
                    if !self.names.contains(&name) {
                        self.names.push(name);
                    }
                }
                Some(':') => self.at += 1,
                Some('i' | 'm' | 's' | '-') => self.modifiers()?,
                _ => return fail("Invalid group"),
            }
        }
        self.disjunction(path)?;
        if !self.eat(')') {
            return fail("Unterminated group");
        }
        self.open -= 1;
        if quantifiable { self.quantifier() } else { Ok(()) }
    }

    fn modifiers(&mut self) -> Check {
        let mut add = String::new();
        let mut remove = String::new();
        let mut removing = false;
        loop {
            match self.peek() {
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
        Ok(())
    }

    fn group_name(&mut self) -> Check<String> {
        let mut name = String::new();
        loop {
            let Some(c) = self.peek() else { return fail("Invalid capture group name") };
            self.at += 1;
            let code = match c {
                '>' if !name.is_empty() => return Ok(name),
                '\\' => {
                    if !self.eat('u') {
                        return fail("Invalid capture group name");
                    }
                    self.unicode_escape(true)?
                }
                c => c as u32,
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
            value = value * 16 + self.peek_at(ahead)?.to_digit(16)?;
        }
        self.at += count;
        Some(value)
    }

    /// After `\u`: the code point of `XXXX`, a surrogate pair, or `{X...}` when `braces` allows it.
    fn unicode_escape(&mut self, braces: bool) -> Check<u32> {
        if braces && self.peek() == Some('{') {
            self.at += 1;
            let start = self.at;
            let mut value = 0u32;
            while let Some(digit) = self.peek().and_then(|c| c.to_digit(16)) {
                value = value.saturating_mul(16).saturating_add(digit);
                self.at += 1;
            }
            if self.at == start || !self.eat('}') || value > 0x10FFFF {
                return fail("Invalid Unicode escape");
            }
            return Ok(value);
        }
        let Some(unit) = self.hex_digits(4) else { return fail("Invalid Unicode escape") };
        if braces && (0xD800..0xDC00).contains(&unit) && self.peek() == Some('\\') && self.peek_at(1) == Some('u') {
            let before = self.at;
            self.at += 2;
            match self.hex_digits(4) {
                Some(trail @ 0xDC00..=0xDFFF) => return Ok(0x10000 + ((unit - 0xD800) << 10) + (trail - 0xDC00)),
                _ => self.at = before,
            }
        }
        Ok(unit)
    }

    fn atom_escape(&mut self) -> Check {
        let Some(c) = self.peek() else { return fail("\\ at end of pattern") };
        match c {
            '1'..='9' => {
                let start = self.at;
                let mut value = 0usize;
                while let Some(digit) = self.peek().and_then(|c| c.to_digit(10)) {
                    value = value.saturating_mul(10).saturating_add(digit as usize);
                    self.at += 1;
                }
                if value <= self.total_groups {
                    return Ok(());
                }
                if self.unicode {
                    return fail("Invalid escape");
                }
                self.at = start;
                if c >= '8' {
                    self.at += 1;
                } else {
                    self.legacy_octal();
                }
                Ok(())
            }
            'k' if self.named => {
                self.at += 1;
                if !self.eat('<') {
                    return fail("Invalid named reference");
                }
                let name = self.group_name()?;
                self.references.push(name);
                Ok(())
            }
            'd' | 'D' | 's' | 'S' | 'w' | 'W' => {
                self.at += 1;
                Ok(())
            }
            'p' | 'P' if self.unicode => {
                self.at += 1;
                self.property(c == 'P').map(|_| ())
            }
            _ => self.character_escape(false).map(|_| ()),
        }
    }

    fn legacy_octal(&mut self) {
        let first = self.peek().and_then(|c| c.to_digit(8)).unwrap_or(0);
        self.at += 1;
        let more = if first <= 3 { 2 } else { 1 };
        for _ in 0..more {
            if self.peek().is_some_and(|c| ('0'..='7').contains(&c)) {
                self.at += 1;
            } else {
                break;
            }
        }
    }

    /// After `\p` or `\P`: the braced property; whether it names a property of strings.
    fn property(&mut self, negated: bool) -> Check<bool> {
        if !self.eat('{') {
            return fail("Invalid property name");
        }
        let start = self.at;
        while self.peek().is_some_and(|c| c != '}') {
            self.at += 1;
        }
        let name: String = self.chars[start..self.at].iter().collect();
        if !self.eat('}') {
            return fail("Invalid property name");
        }
        if self.sets && STRING_PROPERTIES.contains(&name.as_str()) {
            return if negated { fail("Invalid property name") } else { Ok(true) };
        }
        if regex_unicode::parse(&name).is_none() {
            return fail("Invalid property name");
        }
        Ok(false)
    }

    /// A character escape after the backslash; its code point.
    fn character_escape(&mut self, in_class: bool) -> Check<u32> {
        let Some(c) = self.peek() else { return fail("\\ at end of pattern") };
        self.at += 1;
        Ok(match c {
            'f' => 0x0C,
            'n' => 0x0A,
            'r' => 0x0D,
            't' => 0x09,
            'v' => 0x0B,
            'c' => match self.peek() {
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
            '0' if !self.peek().is_some_and(|d| d.is_ascii_digit()) => 0,
            '0'..='7' if !self.unicode => {
                self.at -= 1;
                self.legacy_octal();
                0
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
            c => c as u32,
        })
    }

    /// After `[`.
    fn class(&mut self) -> Check {
        let negated = self.eat('^');
        let strings = if self.sets { self.class_set()? } else { self.class_ranges()? };
        if negated && strings {
            return fail("Negated character class may contain strings");
        }
        Ok(())
    }

    fn class_ranges(&mut self) -> Check<bool> {
        loop {
            match self.peek() {
                None => return fail("Unterminated character class"),
                Some(']') => {
                    self.at += 1;
                    return Ok(false);
                }
                _ => {}
            }
            let first = self.class_atom()?;
            if self.peek() == Some('-') && self.peek_at(1).is_some_and(|c| c != ']') {
                self.at += 1;
                let second = self.class_atom()?;
                match (first, second) {
                    (Member::Character(low), Member::Character(high)) if low > high => return fail("Range out of order in character class"),
                    (Member::Character(_), Member::Character(_)) => {}
                    _ if self.unicode => return fail("Invalid character class"),
                    _ => {}
                }
            }
        }
    }

    fn class_atom(&mut self) -> Check<Member> {
        let Some(c) = self.peek() else { return fail("Unterminated character class") };
        self.at += 1;
        if c != '\\' {
            return Ok(Member::Character(c as u32));
        }
        let Some(escaped) = self.peek() else { return fail("\\ at end of pattern") };
        match escaped {
            'b' => {
                self.at += 1;
                Ok(Member::Character(8))
            }
            'B' if self.unicode => fail("Invalid escape"),
            'd' | 'D' | 's' | 'S' | 'w' | 'W' => {
                self.at += 1;
                Ok(Member::Set { strings: false })
            }
            'p' | 'P' if self.unicode => {
                self.at += 1;
                self.property(escaped == 'P').map(|strings| Member::Set { strings })
            }
            '8' | '9' if !self.unicode => {
                self.at += 1;
                Ok(Member::Character(escaped as u32))
            }
            _ => self.character_escape(true).map(Member::Character),
        }
    }

    /// The members of a `v`-mode class after its `[` and `^`, to its `]`; whether it may match strings.
    fn class_set(&mut self) -> Check<bool> {
        if self.eat(']') {
            return Ok(false);
        }
        let first = self.set_operand()?;
        if self.looking_at("&&") || self.looking_at("--") {
            let operator = self.peek().unwrap_or('&');
            let mut strings = matches!(first, Member::Set { strings: true });
            while self.looking_at(if operator == '&' { "&&" } else { "--" }) {
                self.at += 2;
                if operator == '&' && self.peek() == Some('&') {
                    return fail("Invalid set operation in character class");
                }
                let operand = self.set_operand()?;
                if let Member::Set { strings: more } = operand
                    && operator == '&'
                {
                    strings &= more;
                } else if operator == '&' {
                    strings = false;
                }
            }
            if !self.eat(']') {
                return fail("Invalid set operation in character class");
            }
            return Ok(strings);
        }
        let mut strings = self.range_end(first)?;
        loop {
            match self.peek() {
                None => return fail("Unterminated character class"),
                Some(']') => {
                    self.at += 1;
                    return Ok(strings);
                }
                _ if self.looking_at("&&") || self.looking_at("--") => return fail("Invalid set operation in character class"),
                _ => {}
            }
            let operand = self.set_operand()?;
            strings |= self.range_end(operand)?;
        }
    }

    /// A range may start at a character operand: reads its end; whether the operand may match strings.
    fn range_end(&mut self, start: Member) -> Check<bool> {
        match start {
            Member::Character(low) if self.peek() == Some('-') && !self.looking_at("--") => {
                self.at += 1;
                match self.set_operand()? {
                    Member::Character(high) if low <= high => Ok(false),
                    Member::Character(_) => fail("Range out of order in character class"),
                    Member::Set { .. } => fail("Invalid character class"),
                }
            }
            Member::Character(_) => Ok(false),
            Member::Set { strings } => Ok(strings),
        }
    }

    fn set_operand(&mut self) -> Check<Member> {
        let Some(c) = self.peek() else { return fail("Unterminated character class") };
        self.at += 1;
        match c {
            '[' => {
                let negated = self.eat('^');
                self.enter()?;
                let strings = self.class_set()?;
                self.open -= 1;
                if negated && strings {
                    return fail("Negated character class may contain strings");
                }
                Ok(Member::Set { strings })
            }
            '\\' => self.set_escape(),
            '(' | ')' | '{' | '}' | '/' | '-' | '|' | ']' => fail("Invalid character in character class"),
            c => {
                if self.peek() == Some(c) && "&!#$%*+,.:;<=>?@^`~".contains(c) {
                    return fail("Invalid set operation in character class");
                }
                Ok(Member::Character(c as u32))
            }
        }
    }

    fn set_escape(&mut self) -> Check<Member> {
        let Some(c) = self.peek() else { return fail("\\ at end of pattern") };
        match c {
            'd' | 'D' | 's' | 'S' | 'w' | 'W' => {
                self.at += 1;
                Ok(Member::Set { strings: false })
            }
            'p' | 'P' => {
                self.at += 1;
                self.property(c == 'P').map(|strings| Member::Set { strings })
            }
            'q' => {
                self.at += 1;
                if !self.eat('{') {
                    return fail("Invalid escape");
                }
                let mut strings = false;
                let mut length = 0;
                loop {
                    match self.peek() {
                        None => return fail("Invalid escape"),
                        Some('}') => {
                            self.at += 1;
                            strings |= length != 1;
                            return Ok(Member::Set { strings });
                        }
                        Some('|') => {
                            self.at += 1;
                            strings |= length != 1;
                            length = 0;
                        }
                        Some(_) => {
                            self.string_character()?;
                            length += 1;
                        }
                    }
                }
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

    fn string_character(&mut self) -> Check {
        match self.set_operand_in_string()? {
            Member::Character(_) => Ok(()),
            Member::Set { .. } => fail("Invalid escape"),
        }
    }

    fn set_operand_in_string(&mut self) -> Check<Member> {
        if matches!(self.peek(), Some('[')) {
            return fail("Invalid character in character class");
        }
        self.set_operand()
    }
}

#[cfg(test)]
mod tests {
    use super::check;

    fn accepts(pattern: &str, flags: &str) -> bool {
        check(pattern, flags).is_ok()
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

    #[test]
    fn flags_are_valid_letters_used_once() {
        for flags in ["", "gimsuyd", "v", "dgimsvy"] {
            assert!(super::check_flags(flags).is_ok(), "{flags}");
        }
        for flags in ["gg", "uv", "x", "G"] {
            assert!(super::check_flags(flags).is_err(), "{flags}");
        }
    }
}
