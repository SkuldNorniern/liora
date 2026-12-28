//! Turns the tree into a small program for the machine in `exec`.
use super::data;
use super::parse::{Class, Node};
use super::set::{self, Ranges};
use super::{Flags, PROGRAM_LIMIT, UNROLLED_COUNT};

/// A class as the machine tests it: the first 128 characters by bit, the rest by range.
#[derive(Debug)]
pub(super) struct Matcher {
    ascii: u128,
    ranges: Ranges,
    negated: bool,
}

impl Matcher {
    fn new(ranges: Ranges, negated: bool) -> Matcher {
        let mut ascii = 0u128;
        for &(start, end) in ranges.iter().take_while(|range| range.0 < 128) {
            for c in start..=end.min(127) {
                ascii |= 1 << c;
            }
        }
        Matcher { ascii, ranges, negated }
    }

    #[inline]
    pub fn matches(&self, c: u32) -> bool {
        let found = if c < 128 { self.ascii >> c & 1 != 0 } else { set::contains(&self.ranges, c) };
        found != self.negated
    }
}

#[derive(Clone, Debug)]
pub(super) enum Inst {
    Char { c: u32, back: bool },
    /// A character matched by what it is compared as when case does not matter.
    Folded { c: u32, back: bool },
    Any { dot_all: bool, back: bool },
    Class { index: usize, back: bool },
    Start { multiline: bool },
    End { multiline: bool },
    WordBoundary { yes: bool, extra: bool },
    /// Try `.0` first, `.1` on backtrack.
    Split(usize, usize),
    Jmp(usize),
    Save(usize),
    /// A reference to groups, several when alternatives share a name: the one that took part.
    Backref { groups: (u32, u32), ignore_case: bool, back: bool },
    /// Lookaround whose body is `[pc + 1, end)`, ending in `Match`.
    Look { negate: bool, end: usize },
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

pub(super) struct Compiler {
    pub flags: Flags,
    pub shared: Vec<usize>,
    pub program: Vec<Inst>,
    pub classes: Vec<Matcher>,
    pub registers: usize,
}

fn syntax(message: &str) -> String {
    format!("Invalid regular expression: {message}")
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

    fn canonical(&self, c: u32) -> u32 {
        data::folds().canonical(c, self.flags.unicode)
    }

    fn character(&mut self, c: u32, back: bool) -> Result<(), String> {
        if self.flags.ignore_case {
            let c = self.canonical(c);
            self.emit(Inst::Folded { c, back })?;
        } else {
            self.emit(Inst::Char { c, back })?;
        }
        Ok(())
    }

    pub fn compile(&mut self, node: &Node, names: &[(String, usize)], back: bool) -> Result<(), String> {
        match node {
            Node::Empty => {}
            Node::Char(c) => self.character(*c, back)?,
            Node::Any => {
                self.emit(Inst::Any { dot_all: self.flags.dot_all, back })?;
            }
            Node::Class(class) => self.class(class, back)?,
            Node::Start => {
                self.emit(Inst::Start { multiline: self.flags.multiline })?;
            }
            Node::End => {
                self.emit(Inst::End { multiline: self.flags.multiline })?;
            }
            Node::WordBoundary(yes) => {
                self.emit(Inst::WordBoundary { yes: *yes, extra: self.flags.unicode && self.flags.ignore_case })?;
            }
            Node::Group(inner, index) => match index {
                Some(index) => {
                    let (open, close) = if back { (index * 2 + 1, index * 2) } else { (index * 2, index * 2 + 1) };
                    self.emit(Inst::Save(open))?;
                    self.compile(inner, names, back)?;
                    self.emit(Inst::Save(close))?;
                }
                None => self.compile(inner, names, back)?,
            },
            Node::Look { behind, negate, node } => {
                let at = self.emit(Inst::Look { negate: *negate, end: 0 })?;
                self.compile(node, names, *behind)?;
                self.emit(Inst::Match)?;
                let end = self.program.len();
                self.program[at] = Inst::Look { negate: *negate, end };
            }
            Node::Backref(index) => {
                self.shared.push(*index);
                self.backref(self.shared.len() - 1, back)?;
            }
            Node::NamedBackref(name) => {
                let from = self.shared.len();
                self.shared.extend(names.iter().filter(|(n, _)| n == name).map(|(_, i)| *i));
                if self.shared.len() == from {
                    return Err(syntax("Invalid named capture referenced"));
                }
                self.backref(from, back)?;
            }
            Node::Concat(nodes) => {
                if back {
                    for node in nodes.iter().rev() {
                        self.compile(node, names, back)?;
                    }
                } else {
                    for node in nodes {
                        self.compile(node, names, back)?;
                    }
                }
            }
            Node::Alt(nodes) => {
                let mut jumps = Vec::new();
                for (i, node) in nodes.iter().enumerate() {
                    if i + 1 < nodes.len() {
                        let split = self.emit(Inst::Split(0, 0))?;
                        self.compile(node, names, back)?;
                        jumps.push(self.emit(Inst::Jmp(0))?);
                        let next = self.program.len();
                        self.program[split] = Inst::Split(split + 1, next);
                    } else {
                        self.compile(node, names, back)?;
                    }
                }
                let end = self.program.len();
                for jump in jumps {
                    self.program[jump] = Inst::Jmp(end);
                }
            }
            Node::Scoped(scoped, inner) => {
                let outer = std::mem::replace(&mut self.flags, *scoped);
                let compiled = self.compile(inner, names, back);
                self.flags = outer;
                compiled?;
            }
            Node::Repeat { node, min, max, greedy } => self.repeat(node, *min, *max, *greedy, names, back)?,
        }
        Ok(())
    }

    fn class(&mut self, class: &Class, back: bool) -> Result<(), String> {
        let single = class.strings.is_empty();
        let ranges = if self.flags.ignore_case && !class.closed { set::close(&class.set, self.flags.unicode) } else { class.set.clone() };
        if single {
            self.classes.push(Matcher::new(ranges, class.negated));
            self.emit(Inst::Class { index: self.classes.len() - 1, back })?;
            return Ok(());
        }
        let mut strings: Vec<Vec<u32>> = class.strings.iter().filter(|string| !string.is_empty()).cloned().collect();
        let has_empty = class.strings.iter().any(Vec::is_empty);
        if back {
            strings.iter_mut().for_each(|string| string.reverse());
        }
        strings.sort();
        strings.dedup();
        let present = [!strings.is_empty(), !ranges.is_empty(), has_empty];
        let count = present.iter().filter(|present| **present).count();
        let (mut seen, mut jumps) = (0, Vec::new());
        for (kind, _) in present.iter().enumerate().filter(|(_, present)| **present) {
            seen += 1;
            let split = if seen < count { Some(self.emit(Inst::Split(0, 0))?) } else { None };
            match kind {
                0 => self.trie(&strings, 0, back)?,
                1 => {
                    self.classes.push(Matcher::new(ranges.clone(), false));
                    self.emit(Inst::Class { index: self.classes.len() - 1, back })?;
                }
                _ => {}
            }
            if let Some(split) = split {
                jumps.push(self.emit(Inst::Jmp(0))?);
                let next = self.program.len();
                self.program[split] = Inst::Split(split + 1, next);
            }
        }
        let end = self.program.len();
        for jump in jumps {
            self.program[jump] = Inst::Jmp(end);
        }
        Ok(())
    }

    /// The strings that share their first `depth` characters, tried longest first.
    fn trie(&mut self, strings: &[Vec<u32>], depth: usize, back: bool) -> Result<(), String> {
        let mut groups: Vec<(u32, Vec<&Vec<u32>>)> = Vec::new();
        let mut ends_here = false;
        for string in strings {
            match string.get(depth) {
                None => ends_here = true,
                Some(&c) => match groups.iter_mut().find(|group| group.0 == c) {
                    Some(group) => group.1.push(string),
                    None => groups.push((c, vec![string])),
                },
            }
        }
        let mut jumps = Vec::new();
        for (index, (c, members)) in groups.iter().enumerate() {
            let last = index + 1 == groups.len() && !ends_here;
            let split = if last { None } else { Some(self.emit(Inst::Split(0, 0))?) };
            self.character(*c, back)?;
            let owned: Vec<Vec<u32>> = members.iter().map(|string| (*string).clone()).collect();
            self.trie(&owned, depth + 1, back)?;
            if let Some(split) = split {
                jumps.push(self.emit(Inst::Jmp(0))?);
                let next = self.program.len();
                self.program[split] = Inst::Split(split + 1, next);
            }
        }
        let end = self.program.len();
        for jump in jumps {
            self.program[jump] = Inst::Jmp(end);
        }
        Ok(())
    }

    fn iteration(&mut self, node: &Node, captures: (usize, usize), names: &[(String, usize)], back: bool) -> Result<(), String> {
        if captures.0 < captures.1 {
            self.emit(Inst::ClearCaptures(captures.0 * 2, captures.1 * 2))?;
        }
        self.compile(node, names, back)
    }

    /// A reference to the groups listed in `shared` from `from` on.
    fn backref(&mut self, from: usize, back: bool) -> Result<usize, String> {
        let groups = (from as u32, self.shared.len() as u32);
        self.emit(Inst::Backref { groups, ignore_case: self.flags.ignore_case, back })
    }

    fn counted(&mut self, node: &Node, captures: (usize, usize), bounds: (u32, Option<u32>), greedy: bool, names: &[(String, usize)], back: bool) -> Result<(), String> {
        let (min, max) = bounds;
        let register = self.registers;
        let counter = register as u32;
        self.registers += 2;
        self.emit(Inst::Reset(register))?;
        let head = self.emit(Inst::Loop { counter, min, max: max.unwrap_or(u32::MAX), greedy, exit: 0 })?;
        self.emit(Inst::Enter { counter })?;
        self.iteration(node, captures, names, back)?;
        self.emit(Inst::LoopEnd { counter, min, head: head as u32 })?;
        let exit = self.program.len() as u32;
        self.program[head] = Inst::Loop { counter, min, max: max.unwrap_or(u32::MAX), greedy, exit };
        Ok(())
    }

    fn repeat(&mut self, node: &Node, min: u32, max: Option<u32>, greedy: bool, names: &[(String, usize)], back: bool) -> Result<(), String> {
        let mut captures = (usize::MAX, 0);
        captures_in(node, &mut captures);
        if min > UNROLLED_COUNT || max.is_some_and(|max| max > UNROLLED_COUNT) {
            return self.counted(node, captures, (min, max), greedy, names, back);
        }
        for _ in 0..min {
            self.iteration(node, captures, names, back)?;
        }
        match max {
            None => {
                let register = self.registers;
                self.registers += 1;
                let split = self.emit(Inst::Split(0, 0))?;
                self.emit(Inst::Mark(register))?;
                self.iteration(node, captures, names, back)?;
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
                    self.iteration(node, captures, names, back)?;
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
