//! Finds locals that loops can keep in registers. Their class is a guess, checked on entry.

use super::compile::{operand, shape, target};
use crate::ir::bytecode::{BytecodeChunk, ConstEntry};
use crate::runtime::Value;

const MOST_CARRIED: usize = 24;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Class {
    Int,
    Real,
}

/// Ordered: `max` joins two.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Guess {
    Blank,
    Maybe,
    Number,
    Int,
    Real,
    Other,
}

struct Region {
    start: usize,
    end: usize,
    carried: Vec<usize>,
    written: Vec<usize>,
}

pub(super) struct Loops {
    regions: Vec<Region>,
    pub homes: Vec<Option<(u32, Class)>>,
    pub ints: u32,
    pub doubles: u32,
    words: usize,
    live: Vec<u64>,
}

enum Access {
    Read(usize),
    Write(usize),
}

fn access(code: &[u8], pc: usize) -> Option<Access> {
    Some(match code[pc] {
        0x03 | 0x22 => Access::Read(operand(code, pc + 1, 1)),
        0x08 | 0x3a => Access::Read(operand(code, pc + 1, 2)),
        0x04 => Access::Write(operand(code, pc + 1, 1)),
        0x09 => Access::Write(operand(code, pc + 1, 2)),
        _ => return None,
    })
}

impl Loops {
    /// `values`: what the locals hold now. `refused`: wrong guesses so far.
    pub fn find(chunk: &BytecodeChunk, depth: &[Option<u32>], shared: &[bool], values: &[Value], refused: &[u8]) -> Self {
        let code = &chunk.code;
        let locals = shared.len();
        let words = locals.div_ceil(64);
        let mut found = Self { regions: Vec::new(), homes: vec![None; locals], ints: 0, doubles: 0, words, live: Vec::new() };
        let starts: Vec<usize> = (0..code.len()).filter(|pc| depth[*pc].is_some()).collect();
        for &pc in &starts {
            let Some(to) = target(code, pc).filter(|to| *to <= pc) else { continue };
            match found.regions.iter_mut().find(|region| region.start == to) {
                Some(region) => region.end = region.end.max(pc),
                None => found.regions.push(Region { start: to, end: pc, carried: Vec::new(), written: Vec::new() }),
            }
        }
        if found.regions.is_empty() {
            return found;
        }
        found.find_live(chunk, &starts);
        let stores = guesses(chunk, depth, &starts, shared, values);
        let inside = |region: &Region, pc: usize| (region.start..=region.end).contains(&pc);
        let mut uses = vec![0u32; locals];
        for &pc in &starts {
            if let Some(Access::Read(slot) | Access::Write(slot)) = access(code, pc)
                && slot < locals
            {
                let nested = found.regions.iter().filter(|region| inside(region, pc)).count() as u32;
                uses[slot] = uses[slot].saturating_add(1 << (3 * nested.min(6)));
            }
        }
        let class = |slot: usize| {
            let stored = stores.iter().filter(|store| store.1 == slot && store.2 != Guess::Other).map(|store| store.2).max();
            let now = match values.get(slot) {
                Some(Value::Int(_)) => Guess::Int,
                Some(Value::Number(_)) => Guess::Real,
                _ => Guess::Blank,
            };
            let class = match stored.unwrap_or(Guess::Blank).max(now) {
                Guess::Int => Class::Int,
                Guess::Real | Guess::Number => Class::Real,
                _ => return None,
            };
            match refused.get(slot) {
                Some(0) | None => Some(class),
                Some(1) => Some(Class::Real),
                _ => None,
            }
        };
        let classes: Vec<Option<Class>> = (0..locals).map(|slot| if shared[slot] { None } else { class(slot) }).collect();
        let mut wanted: Vec<usize> = Vec::new();
        for at in 0..found.regions.len() {
            let region = &found.regions[at];
            let mut touched: Vec<(usize, bool)> = Vec::new();
            for &pc in starts.iter().filter(|pc| inside(region, **pc)) {
                match access(code, pc) {
                    Some(Access::Read(slot)) if slot < locals => touched.push((slot, false)),
                    Some(Access::Write(slot)) if slot < locals => touched.push((slot, true)),
                    _ => {}
                }
            }
            touched.sort_unstable();
            touched.dedup();
            let written = touched.iter().filter(|(slot, writes)| *writes && !shared[*slot]).map(|(slot, _)| *slot).collect();
            let spoilt = |slot: usize| stores.iter().any(|store| store.1 == slot && store.2 == Guess::Other && inside(region, store.0));
            let mut carried: Vec<usize> = touched.iter().map(|(slot, _)| *slot).collect();
            carried.dedup();
            carried.retain(|slot| classes[*slot].is_some() && found.is_live(region.start, *slot) && !spoilt(*slot));
            wanted.extend(&carried);
            let region = &mut found.regions[at];
            (region.carried, region.written) = (carried, written);
        }
        wanted.sort_unstable_by_key(|slot| (std::cmp::Reverse(uses[*slot]), *slot));
        wanted.dedup();
        wanted.truncate(MOST_CARRIED);
        for slot in wanted {
            let Some(class) = classes[slot] else { continue };
            let count = if class == Class::Int { &mut found.ints } else { &mut found.doubles };
            found.homes[slot] = Some((*count, class));
            *count += 1;
        }
        found
    }

    fn find_live(&mut self, chunk: &BytecodeChunk, starts: &[usize]) {
        let (code, words) = (&chunk.code, self.words);
        self.live = vec![0; code.len() * words];
        let mut handled = vec![0u64; words];
        loop {
            let mut grew = false;
            for handler in &chunk.handlers {
                let at = handler.handler_pc as usize;
                if at < code.len() {
                    for word in 0..words {
                        handled[word] |= self.live[at * words + word];
                    }
                }
            }
            for &pc in starts.iter().rev() {
                let mut now = handled.clone();
                let mut join = |live: &[u64], to: usize| {
                    for word in 0..words {
                        now[word] |= live[to * words + word];
                    }
                };
                match shape(code, pc) {
                    None => now.fill(u64::MAX),
                    Some((length, _, _)) => {
                        if let Some(to) = target(code, pc) {
                            join(&self.live, to);
                        }
                        if pc + length < code.len() && !matches!(code[pc], 0x20 | 0x21 | 0x31 | 0x65) {
                            join(&self.live, pc + length);
                        }
                    }
                }
                match access(code, pc) {
                    Some(Access::Read(slot)) if slot / 64 < words => now[slot / 64] |= 1 << (slot % 64),
                    Some(Access::Write(slot)) if slot / 64 < words => {
                        now[slot / 64] &= !(1 << (slot % 64)) | handled[slot / 64];
                    }
                    _ => {}
                }
                let kept = &mut self.live[pc * words..(pc + 1) * words];
                if kept != now.as_slice() {
                    grew = true;
                    kept.copy_from_slice(&now);
                }
            }
            if !grew {
                return;
            }
        }
    }

    pub fn is_live(&self, pc: usize, slot: usize) -> bool {
        self.live.is_empty() || self.live[pc * self.words + slot / 64] >> (slot % 64) & 1 != 0
    }

    pub fn is_inside(&self, pc: usize) -> bool {
        self.regions.iter().any(|region| (region.start..=region.end).contains(&pc))
    }

    pub fn is_carried(&self, pc: usize, slot: usize) -> bool {
        self.regions.iter().any(|region| (region.start..=region.end).contains(&pc) && region.carried.contains(&slot))
    }

    /// Locals in registers where a block begins at `pc`.
    pub fn carried(&self, pc: usize) -> Vec<usize> {
        let mut slots = self.of_regions(pc, |region| &region.carried);
        slots.retain(|slot| self.homes[*slot].is_some() && self.is_live(pc, *slot));
        slots
    }

    /// Locals the loops around `pc` write, dead at `pc`.
    pub fn spent(&self, pc: usize) -> Vec<usize> {
        let mut slots = self.of_regions(pc, |region| &region.written);
        slots.retain(|slot| !self.is_live(pc, *slot));
        slots
    }

    fn of_regions(&self, pc: usize, pick: impl Fn(&Region) -> &Vec<usize>) -> Vec<usize> {
        let around = self.regions.iter().filter(|region| (region.start..=region.end).contains(&pc));
        let mut slots: Vec<usize> = around.flat_map(|region| pick(region).iter().copied()).collect();
        slots.sort_unstable();
        slots.dedup();
        slots
    }
}

/// `(pc, local, guess)` of each store.
fn guesses(chunk: &BytecodeChunk, depth: &[Option<u32>], starts: &[usize], shared: &[bool], values: &[Value]) -> Vec<(usize, usize, Guess)> {
    let code = &chunk.code;
    let mut slots: Vec<Guess> = (0..shared.len())
        .map(|slot| match values.get(slot) {
            Some(Value::Int(_)) => Guess::Int,
            Some(Value::Number(_)) => Guess::Real,
            _ => Guess::Blank,
        })
        .collect();
    let mut stores = Vec::new();
    for _ in 0..4 {
        stores.clear();
        let before = slots.clone();
        let mut stack: Vec<Guess> = Vec::new();
        for &pc in starts {
            stack.resize(depth[pc].unwrap_or(0) as usize, Guess::Maybe);
            let Some((_, takes, gives)) = shape(code, pc) else { continue };
            let mut taken = [Guess::Maybe; 2];
            for at in 0..takes {
                let value = stack.pop().unwrap_or(Guess::Maybe);
                if at < 2 {
                    taken[at] = value;
                }
            }
            let [b, a] = taken;
            let both = |loose: Guess| match (a, b) {
                (Guess::Int, Guess::Int) => Guess::Int,
                (Guess::Real, _) | (_, Guess::Real) => Guess::Real,
                _ => loose,
            };
            let constant = |index: usize| match chunk.constants.get(index) {
                Some(ConstEntry::Int(value)) if i32::try_from(*value).is_ok() => Guess::Int,
                Some(ConstEntry::Int(_) | ConstEntry::Float(_)) => Guess::Real,
                Some(ConstEntry::Uninit) => Guess::Blank,
                Some(ConstEntry::Global(_)) => Guess::Maybe,
                _ => Guess::Other,
            };
            let given = match code[pc] {
                0x01 => constant(operand(code, pc + 1, 1)),
                0x0f => constant(operand(code, pc + 1, 2)),
                0x47 => constant(operand(code, pc + 1, 4)),
                0x03 | 0x08 => match access(code, pc) {
                    Some(Access::Read(slot)) if shared.get(slot) == Some(&false) => slots[slot].max(Guess::Maybe),
                    _ => Guess::Maybe,
                },
                0x04 | 0x09 => {
                    if let Some(Access::Write(slot)) = access(code, pc)
                        && slot < slots.len()
                    {
                        stores.push((pc, slot, b));
                        if b != Guess::Other {
                            slots[slot] = slots[slot].max(b);
                        }
                    }
                    continue;
                }
                0x06 => {
                    stack.extend([b, b]);
                    continue;
                }
                0x07 => {
                    stack.extend([b, a]);
                    continue;
                }
                0x10 if a == Guess::Other || b == Guess::Other => Guess::Other,
                0x10 => both(Guess::Maybe),
                0x11 | 0x12 | 0x15 => both(Guess::Number),
                0x13 | 0x16 => Guess::Real,
                0x1e | 0x1f | 0x23..=0x27 => Guess::Int,
                0x69..=0x6b | 0x6d | 0x6e => match b {
                    Guess::Int | Guess::Real => b,
                    _ => Guess::Number,
                },
                0x14 | 0x17..=0x1d | 0x28..=0x2c | 0x50 | 0x51 | 0x56 | 0x5c | 0x6c | 0x73 => Guess::Other,
                _ => Guess::Maybe,
            };
            stack.extend(std::iter::repeat_n(given, gives));
        }
        if slots == before {
            break;
        }
    }
    stores
}
