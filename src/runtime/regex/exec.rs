//! The machine: a backtracking run of a compiled program over the units of a text.
use super::compile::Inst;
use super::{Captures, Regex, STEP_LIMIT, fold_of};

#[inline(always)]
fn fold_char(c: u32, unicode: bool) -> u32 {
    if c < 0x80 {
        if (0x61..0x7B).contains(&c) { c - 0x20 } else { c }
    } else {
        fold_of(c, unicode)
    }
}

/// A unit of text: a byte of an ASCII text or a UTF-16 unit.
pub(super) trait Unit: Copy {
    fn code(self) -> u32;
}

impl Unit for u8 {
    #[inline(always)]
    fn code(self) -> u32 {
        u32::from(self)
    }
}

impl Unit for u16 {
    #[inline(always)]
    fn code(self) -> u32 {
        u32::from(self)
    }
}

enum Undo {
    Branch { pc: u32, pos: usize },
    /// `usize::MAX` is a slot without a position.
    Slot { slot: u32, old: usize },
    Register { register: u32, old: usize },
}

const _: () = assert!(std::mem::size_of::<Undo>() == 16);

impl Undo {
    #[inline(always)]
    fn slot(slot: usize, old: Option<usize>) -> Undo {
        Undo::Slot { slot: slot as u32, old: old.unwrap_or(usize::MAX) }
    }
}

struct Run<'a, U> {
    regex: &'a Regex,
    text: &'a [U],
    unicode: bool,
    slots: Vec<Option<usize>>,
    registers: Vec<usize>,
    steps: u64,
}

fn is_line_terminator(c: u32) -> bool {
    matches!(c, 0x0A | 0x0D | 0x2028 | 0x2029)
}

fn is_word(c: u32, extra: bool) -> bool {
    c < 128 && (c as u8).is_ascii_alphanumeric() || c == 0x5F || extra && matches!(c, 0x17F | 0x212A)
}

impl<U: Unit> Run<'_, U> {
    fn set_slot(&mut self, undo: &mut Vec<Undo>, slot: usize, value: Option<usize>) {
        undo.push(Undo::slot(slot, self.slots[slot]));
        self.slots[slot] = value;
    }

    /// The character at `pos` and where it ends, or `None` at the end.
    #[inline(always)]
    fn next(&self, pos: usize) -> Option<(u32, usize)> {
        let first = self.text.get(pos)?.code();
        if self.unicode && (0xD800..0xDC00).contains(&first) {
            if let Some(second) = self.text.get(pos + 1).map(|unit| unit.code()).filter(|second| (0xDC00..0xE000).contains(second)) {
                return Some((0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00), pos + 2));
            }
        }
        Some((first, pos + 1))
    }

    /// The character before `pos` and where it starts, or `None` at the start.
    #[inline(always)]
    fn previous(&self, pos: usize) -> Option<(u32, usize)> {
        let last = self.text.get(pos.checked_sub(1)?)?.code();
        if self.unicode && (0xDC00..0xE000).contains(&last) && pos >= 2 {
            let first = self.text[pos - 2].code();
            if (0xD800..0xDC00).contains(&first) {
                return Some((0x10000 + ((first - 0xD800) << 10) + (last - 0xDC00), pos - 2));
            }
        }
        Some((last, pos - 1))
    }

    #[inline(always)]
    fn read(&self, pos: usize, back: bool) -> Option<(u32, usize)> {
        if back { self.previous(pos) } else { self.next(pos) }
    }

    /// Where the text at `pos` stops repeating what the group captured, or `None` when it differs.
    fn backref(&self, (from, to): (u32, u32), ignore_case: bool, back: bool, pos: usize) -> Option<usize> {
        let taken = self.regex.shared[from as usize..to as usize].iter().find_map(|index| match (self.slots[index * 2], self.slots[index * 2 + 1]) {
            (Some(start), Some(end)) if start <= end => Some(&self.text[start..end]),
            _ => None,
        });
        let Some(taken) = taken else { return Some(pos) };
        let (start, end) = if back { (pos.checked_sub(taken.len())?, pos) } else { (pos, pos + taken.len()) };
        let here = self.text.get(start..end)?;
        let same = if ignore_case { self.same_folded(taken, here) } else { taken.iter().zip(here).all(|(a, b)| a.code() == b.code()) };
        let edge = if back { start } else { end };
        (same && !self.splits_pair(edge)).then_some(edge)
    }

    /// Whether `pos` is between the halves of a pair, which `u` and `v` never match across.
    fn splits_pair(&self, pos: usize) -> bool {
        self.unicode && pos > 0 && pos < self.text.len() && (0xD800..0xDC00).contains(&self.text[pos - 1].code()) && (0xDC00..0xE000).contains(&self.text[pos].code())
    }

    fn same_folded(&self, a: &[U], b: &[U]) -> bool {
        let (left, right) = (Run { regex: self.regex, text: a, unicode: self.unicode, slots: Vec::new(), registers: Vec::new(), steps: 0 }, Run { regex: self.regex, text: b, unicode: self.unicode, slots: Vec::new(), registers: Vec::new(), steps: 0 });
        let (mut x, mut y) = (0, 0);
        while let (Some((c, next_x)), Some((d, next_y))) = (left.next(x), right.next(y)) {
            if c != d && fold_char(c, self.unicode) != fold_char(d, self.unicode) {
                return false;
            }
            (x, y) = (next_x, next_y);
        }
        x == a.len() && y == b.len()
    }

    fn word_at(&self, pos: usize, extra: bool) -> bool {
        self.next(pos).is_some_and(|(c, _)| is_word(c, extra))
    }

    fn word_before(&self, pos: usize, extra: bool) -> bool {
        self.previous(pos).is_some_and(|(c, _)| is_word(c, extra))
    }

    /// Runs from `pc` at `pos` up to a `Match`. Returns where it ended.
    fn run(&mut self, mut pc: usize, mut pos: usize) -> Option<usize> {
        let mut undo: Vec<Undo> = Vec::new();
        loop {
            self.steps += 1;
            if self.steps > STEP_LIMIT {
                return None;
            }
            let ok = match &self.regex.program[pc] {
                Inst::Char { c, back } => match self.read(pos, *back) {
                    Some((found, next)) if found == *c => {
                        pos = next;
                        pc += 1;
                        true
                    }
                    _ => false,
                },
                Inst::Folded { c, back } => match self.read(pos, *back) {
                    Some((found, next)) if found == *c || fold_char(found, self.unicode) == *c => {
                        pos = next;
                        pc += 1;
                        true
                    }
                    _ => false,
                },
                Inst::Any { dot_all, back } => match self.read(pos, *back) {
                    Some((found, next)) if *dot_all || !is_line_terminator(found) => {
                        pos = next;
                        pc += 1;
                        true
                    }
                    _ => false,
                },
                Inst::Class { index, back } => match self.read(pos, *back) {
                    Some((found, next)) if self.regex.classes[*index].matches(found) => {
                        pos = next;
                        pc += 1;
                        true
                    }
                    _ => false,
                },
                Inst::Start { multiline } => {
                    let ok = pos == 0 || *multiline && is_line_terminator(self.text[pos - 1].code());
                    pc += 1;
                    ok
                }
                Inst::End { multiline } => {
                    let ok = pos == self.text.len() || *multiline && is_line_terminator(self.text[pos].code());
                    pc += 1;
                    ok
                }
                Inst::WordBoundary { yes, extra } => {
                    let (before, after) = (self.word_before(pos, *extra), self.word_at(pos, *extra));
                    pc += 1;
                    (before != after) == *yes
                }
                Inst::Split(first, second) => {
                    undo.push(Undo::Branch { pc: *second as u32, pos });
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
                Inst::Backref { groups, ignore_case, back } => match self.backref(*groups, *ignore_case, *back, pos) {
                    Some(end) => {
                        pos = end;
                        pc += 1;
                        true
                    }
                    None => false,
                },
                Inst::Look { negate, end } => {
                    let (negate, end) = (*negate, *end);
                    let saved = self.slots.clone();
                    let found = self.run(pc + 1, pos).is_some();
                    if found != negate {
                        if negate {
                            self.slots = saved;
                        } else {
                            for (slot, old) in saved.into_iter().enumerate() {
                                if self.slots[slot] != old {
                                    undo.push(Undo::slot(slot, old));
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
                    undo.push(Undo::Register { register: register as u32, old: self.registers[register] });
                    self.registers[register] = pos;
                    pc += 1;
                    true
                }
                Inst::Reset(register) => {
                    let register = *register;
                    undo.push(Undo::Register { register: register as u32, old: self.registers[register] });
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
                        undo.push(Undo::Branch { pc: exit as u32, pos });
                        pc += 1;
                    } else {
                        undo.push(Undo::Branch { pc: pc as u32 + 1, pos });
                        pc = exit;
                    }
                    true
                }
                Inst::Enter { counter } => {
                    let (counter, mark) = (*counter as usize, *counter as usize + 1);
                    undo.push(Undo::Register { register: mark as u32, old: self.registers[mark] });
                    undo.push(Undo::Register { register: counter as u32, old: self.registers[counter] });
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
                Inst::Match => return Some(pos),
            };
            if ok {
                continue;
            }
            loop {
                match undo.pop() {
                    None => return None,
                    Some(Undo::Slot { slot, old }) => self.slots[slot as usize] = (old != usize::MAX).then_some(old),
                    Some(Undo::Register { register, old }) => self.registers[register as usize] = old,
                    Some(Undo::Branch { pc: next, pos: at }) => {
                        pc = next as usize;
                        pos = at;
                        break;
                    }
                }
            }
        }
    }

    fn step(&self, at: usize) -> usize {
        self.next(at).map_or(at + 1, |(_, next)| next)
    }

    /// The first match from `start`: at `start` only when `sticky`.
    fn find(&mut self, mut start: usize, sticky: bool) -> Option<Captures> {
        if self.unicode && start > 0 && self.previous(start + 1).is_some_and(|(_, from)| from < start) {
            start -= 1;
        }
        let regex = self.regex;
        let len = self.text.len();
        let last = if sticky { start } else { len };
        let first = regex.program.iter().find(|inst| !matches!(inst, Inst::Save(_)));
        let first_class = match first {
            Some(Inst::Class { index, back: false }) => Some(&regex.classes[*index]),
            _ => None,
        };
        let mut at = start;
        while at <= last && at <= len {
            if let Some(starts) = &regex.starts {
                let [(only, false)] = **starts else {
                    let ok = self.text.get(at).is_some_and(|unit| starts.iter().any(|&(c, folded)| if folded { fold_char(unit.code(), self.unicode) == c } else { unit.code() == c }));
                    if !ok {
                        at = self.step(at);
                        continue;
                    }
                    if let Some(end) = self.attempt(at) {
                        return Some(end);
                    }
                    if self.steps > STEP_LIMIT {
                        return None;
                    }
                    at = self.step(at);
                    continue;
                };
                if !sticky {
                    match self.text[at.min(len)..].iter().position(|unit| unit.code() == only) {
                        Some(skip) => at += skip,
                        None => return None,
                    }
                } else if self.text.get(at).is_none_or(|unit| unit.code() != only) {
                    return None;
                }
            }
            if let Some(class) = first_class
                && !self.next(at).is_some_and(|(c, _)| class.matches(c))
            {
                at = self.step(at);
                continue;
            }
            if let Some(found) = self.attempt(at) {
                return Some(found);
            }
            if self.steps > STEP_LIMIT {
                return None;
            }
            at = self.step(at);
        }
        None
    }

    fn attempt(&mut self, at: usize) -> Option<Captures> {
        self.slots.iter_mut().for_each(|slot| *slot = None);
        let end = self.run(0, at)?;
        let mut captures = Vec::with_capacity(self.regex.groups + 1);
        captures.push(Some((at, end)));
        for group in 1..=self.regex.groups {
            captures.push(match (self.slots[group * 2], self.slots[group * 2 + 1]) {
                (Some(s), Some(e)) if s <= e => Some((s, e)),
                _ => None,
            });
        }
        Some(captures)
    }
}

pub(super) fn find<U: Unit>(regex: &Regex, text: &[U], start: usize, sticky: bool) -> Option<Captures> {
    let mut run = Run { regex, text, unicode: regex.flags.unicode, slots: vec![None; (regex.groups + 1) * 2], registers: vec![usize::MAX; regex.registers], steps: 0 };
    run.find(start, sticky)
}
