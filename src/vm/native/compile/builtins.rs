//! Calls of a few built-in functions and reads of characters without leaving compiled code.

use lamina::mir::{FloatBinOp, FloatCmpOp, IntBinOp, IntCmpOp};

use super::super::emit::{I8, I32, I64, Int, Label};
use super::super::Wrong;
use super::super::loops::Class;
use super::{Compiler, DOUBLE, Exit, INT, LOCALS, Layout, NUMERIC, Note, Operand, STRING, operand, tag, target};
use crate::ir::bytecode::{BytecodeChunk, ConstEntry};
use crate::runtime::builtins::resolve;
use crate::runtime::{Heap, JsStr, js_str};

#[derive(Clone, Copy, PartialEq)]
enum Known {
    Floor,
    Ceil,
    Trunc,
    Round,
    Sqrt,
    Abs,
    Min,
    Max,
    CharCodeAt,
}

const KNOWN: [(&str, &str, usize, Known); 9] = [
    ("Math", "floor", 1, Known::Floor),
    ("Math", "ceil", 1, Known::Ceil),
    ("Math", "trunc", 1, Known::Trunc),
    ("Math", "round", 1, Known::Round),
    ("Math", "sqrt", 1, Known::Sqrt),
    ("Math", "abs", 1, Known::Abs),
    ("Math", "min", 2, Known::Min),
    ("Math", "max", 2, Known::Max),
    ("String", "charCodeAt", 1, Known::CharCodeAt),
];

/// A read of a builtin from an object in a global, which gives the same until one of the epochs moves.
#[derive(Clone)]
pub(super) struct Steady {
    global: usize,
    read: usize,
    object: usize,
    builtin: u32,
    /// Places and what is there.
    names: [(usize, u64); 2],
    chain: u64,
    all: u64,
}

fn steady(chunk: &BytecodeChunk, heap: &Heap, (global, read): (usize, usize), category: &str, name: &str) -> Option<Steady> {
    let index = match chunk.code[global] {
        0x01 => operand(&chunk.code, global + 1, 1),
        0x0f => operand(&chunk.code, global + 1, 2),
        _ => return None,
    };
    let Some(ConstEntry::Global(holder)) = chunk.constants.get(index) else { return None };
    if **holder != *category {
        return None;
    }
    let (object, builtin) = heap.steady_builtin(category, name)?;
    let names = [category, name].map(|key| {
        let place = heap.prop_epoch_place(key);
        // SAFETY: the heap's own table.
        (place, unsafe { *(place as *const u64) })
    });
    Some(Steady { global, read, object, builtin, names, chain: heap.chain_epoch, all: heap.prop_epoch_all }).filter(|steady| Some(steady.builtin) == resolve(category, name))
}

/// Finds calls of methods named like one of `KNOWN`. The code goes on after them without the
/// interpreter, so no entry is needed there.
pub(super) fn find_inline(chunk: &BytecodeChunk, layout: &mut Layout, heap: &Heap, wrong: &Wrong) {
    let code = &chunk.code;
    let mut kept: Vec<usize> = chunk.handlers.iter().map(|handler| handler.handler_pc as usize).collect();
    let starts: Vec<usize> = (0..code.len()).filter(|pc| layout.depth[*pc].is_some()).collect();
    kept.extend(starts.iter().filter_map(|pc| target(code, *pc).filter(|to| to <= pc)));
    let depth = |pc: usize| layout.depth[pc].unwrap_or(0) as usize;
    let (mut found, mut fixed) = (Vec::new(), Vec::new());
    for (index, _) in starts.iter().enumerate().filter(|(_, pc)| code[**pc] == 0x06) {
        let Some(&read) = starts.get(index + 1) else { continue };
        let size = match code[read] {
            0x52 => 1,
            0x57 => 2,
            0x48 => 4,
            _ => continue,
        };
        let Some(ConstEntry::String(name)) = chunk.constants.get(operand(code, read + 1, size)) else { continue };
        if !KNOWN.iter().any(|known| **name == *known.1) {
            continue;
        }
        let callee = depth(read) - 1;
        for &pc in starts[index + 2..].iter().take_while(|pc| depth(**pc) > callee) {
            let count = if code[pc] == 0x42 { operand(code, pc + 1, 1) } else { continue };
            if depth(pc) != callee + count + 1 {
                continue;
            }
            if let Some(known) = KNOWN.iter().position(|known| **name == *known.1 && known.2 == count)
                && !wrong.is_strange(pc)
            {
                found.push((pc, known));
                let global = index.checked_sub(1).map(|before| starts[before]);
                if let Some(global) = global.filter(|global| !wrong.is_strange(*global) && !layout.jumped_to[starts[index]] && !layout.jumped_to[read]) {
                    fixed.extend(steady(chunk, heap, (global, read), KNOWN[known].0, name));
                }
            }
            break;
        }
    }
    let after = |entry: &usize| found.iter().any(|(pc, _)| pc + 2 == *entry);
    layout.entries.retain(|entry| *entry == 0 || kept.contains(entry) || !after(entry));
    layout.inline = found;
    fixed.retain(|steady| layout.entries.binary_search(&steady.read).is_err());
    layout.steady = fixed;
}

impl Compiler<'_> {
    /// Runs the parts of a steady read that are at `pc`.
    pub(super) fn steady(&mut self, pc: usize) -> bool {
        let Some(steady) = self.layout.steady.iter().find(|steady| steady.global == pc || steady.read == pc).cloned() else { return false };
        if steady.read == pc {
            self.pop();
            self.push(Operand::Builtin(steady.builtin));
            return true;
        }
        let strange = self.emit.label();
        self.exits.push(Exit { label: strange, pc, state: self.state.clone(), wrong: Some(Note::Number(pc)) });
        for (place, seen) in steady.names {
            let (word, is) = (self.int(), self.int());
            self.emit.copy(word, Int::Is(place as i64));
            self.emit.load(I64, word, word, 0);
            self.emit.compare(IntCmpOp::Eq, is, Int::Reg(word), Int::Is(seen as i64));
            self.need(is, strange);
        }
        self.heap_field(std::mem::offset_of!(Heap, chain_epoch), Int::Is(steady.chain as i64), strange);
        self.heap_field(std::mem::offset_of!(Heap, prop_epoch_all), Int::Is(steady.all as i64), strange);
        self.push(Operand::Object(steady.object));
        true
    }

    pub(super) fn inline_at(&self, pc: usize) -> Option<usize> {
        self.layout.inline.iter().find(|(at, _)| *at == pc).map(|(_, known)| *known)
    }

    /// A call with `count` arguments of what is likely `KNOWN[known]`.
    pub(super) fn known_call(&mut self, known: usize, count: usize, next: usize) -> Option<()> {
        let callee = self.state.stack.len().checked_sub(count + 1)?;
        let (category, name, _, known) = KNOWN[known];
        let arguments: Vec<Operand> = self.state.stack[callee + 1..].to_vec();
        let below = callee.checked_sub(1)?;
        let receiver = self.state.stack[below];
        let strange = self.emit.label();
        self.exits.push(Exit { label: strange, pc: self.pc, state: self.state.clone(), wrong: Some(Note::Number(self.pc)) });
        let kinds = if known == Known::CharCodeAt { INT } else { NUMERIC };
        let possible = arguments.iter().all(|argument| self.kinds(*argument) & kinds != 0);
        let text = self.place(receiver, below);
        let possible = possible && (text.is_some() || known != Known::CharCodeAt);
        let is_steady = matches!(self.state.stack[callee], Operand::Builtin(_));
        let place = self.place(self.state.stack[callee], callee).or(is_steady.then_some((LOCALS, 0))).filter(|_| possible);
        let (Some(place), Some(id)) = (place, resolve(category, name)) else {
            self.emit.jump(strange);
            let dead = self.emit.label();
            self.emit.start(dead);
            self.state.stack.truncate(below);
            self.push(Operand::Int(0));
            return Some(());
        };
        let text = text.filter(|_| known == Known::CharCodeAt);
        if !is_steady {
            let (tag, is, found) = (self.tag_of(place.0, place.1), self.int(), self.int());
            self.emit.compare(IntCmpOp::Eq, is, Int::Reg(tag), Int::Is(tag::BUILTIN));
            self.need(is, strange);
            self.emit.load(I32, found, place.0, place.1 + 4);
            self.emit.compare(IntCmpOp::Eq, is, Int::Reg(found), Int::Is(i64::from(id as i32)));
            self.need(is, strange);
        }

        let first = callee + 1;
        let whole = |compiler: &mut Self| {
            let (mut wholes, mut widest) = (Vec::new(), 0);
            for (index, argument) in arguments.iter().enumerate() {
                let (value, bits) = compiler.whole(*argument, first + index)?;
                wholes.push(value);
                widest = widest.max(bits);
            }
            Some((wholes, widest))
        };
        let result = if let Some(text) = text {
            let index = self.whole_or(arguments[0], first, strange);
            let byte = self.ascii_at(text, index, strange);
            Operand::Whole { register: byte, bits: 8 }
        } else if known != Known::Sqrt && let Some((wholes, bits)) = whole(self) {
            self.known_whole(known, &wholes, bits)
        } else if matches!(known, Known::Min | Known::Max | Known::Abs) && possible_ints(self, &arguments) && self.wants_int(next) {
            let wholes: Vec<Int> = arguments.iter().enumerate().map(|(index, argument)| self.whole_or(*argument, first + index, strange)).collect();
            self.known_whole(known, &wholes, 31)
        } else {
            let reals: Vec<u32> = arguments.iter().enumerate().map(|(index, argument)| self.real(*argument, first + index, strange)).collect();
            self.known_real(known, &reals, strange)
        };
        self.state.stack.truncate(below);
        self.forget(receiver, below);
        self.push(result);
        Some(())
    }

    fn wants_int(&self, next: usize) -> bool {
        match self.wanted(next) {
            Some(class) => class == Class::Int,
            None => !self.wrong.wants_doubles(),
        }
    }

    fn known_whole(&mut self, known: Known, values: &[Int], bits: u32) -> Operand {
        let (register, is) = (self.int(), self.int());
        self.emit.copy(register, values[0]);
        let (change, done) = (self.emit.label(), self.emit.label());
        let (op, other) = match known {
            Known::Abs => (IntCmpOp::SLt, Int::Is(0)),
            Known::Min => (IntCmpOp::SGt, values[1]),
            Known::Max => (IntCmpOp::SLt, values[1]),
            _ => return Operand::Whole { register, bits },
        };
        self.emit.compare(op, is, Int::Reg(register), other);
        self.emit.branch(is, change, done);
        self.emit.start(change);
        match known {
            Known::Abs => self.emit.int(IntBinOp::Sub, register, Int::Is(0), Int::Reg(register)),
            _ => self.emit.copy(register, other),
        }
        self.emit.jump(done);
        self.emit.start(done);
        // The smallest integer has no positive twin of its size.
        Operand::Whole { register, bits: bits + u32::from(known == Known::Abs) }
    }

    fn known_real(&mut self, known: Known, values: &[u32], strange: Label) -> Operand {
        let (value, result, is) = (values[0], self.double(), self.int());
        let (one, other, done) = (self.emit.label(), self.emit.label(), self.emit.label());
        match known {
            Known::Sqrt => self.emit.square_root(result, value),
            Known::Abs => {
                self.emit.double_constant(result, 0.0);
                self.emit.compare_double(FloatCmpOp::Lt, is, value, result);
                self.emit.branch(is, one, other);
                self.emit.start(one);
                self.emit.negate_double(result, value);
                self.emit.jump(done);
                self.emit.start(other);
                // -0 becomes 0.
                self.emit.double(FloatBinOp::FAdd, result, value, result);
                self.emit.jump(done);
                self.emit.start(done);
            }
            Known::Min | Known::Max => {
                let (rest, second) = (self.emit.label(), values[1]);
                let (wins, loses) = if known == Known::Min { (FloatCmpOp::Lt, FloatCmpOp::Gt) } else { (FloatCmpOp::Gt, FloatCmpOp::Lt) };
                self.emit.compare_double(wins, is, value, second);
                self.emit.branch(is, one, rest);
                self.emit.start(one);
                self.emit.copy_double(result, value);
                self.emit.jump(done);
                self.emit.start(rest);
                self.emit.compare_double(loses, is, value, second);
                let same = self.emit.label();
                self.emit.branch(is, other, same);
                self.emit.start(other);
                self.emit.copy_double(result, second);
                self.emit.jump(done);
                self.emit.start(same);
                // Only zeros differ when equal, and NaN is not.
                self.emit.double_constant(result, 0.0);
                self.emit.compare_double(FloatCmpOp::Eq, is, value, result);
                let (zero, equal) = (self.emit.label(), self.emit.label());
                self.emit.branch(is, zero, equal);
                self.emit.start(zero);
                self.need_positive(value, strange);
                self.need_positive(second, strange);
                self.emit.jump(done);
                self.emit.start(equal);
                self.emit.compare_double(FloatCmpOp::Eq, is, value, second);
                self.need(is, strange);
                self.emit.copy_double(result, value);
                self.emit.jump(done);
                self.emit.start(done);
            }
            _ => return self.rounded(known, value, strange),
        }
        Operand::Real(result)
    }

    /// Goes to `otherwise` for a double with its sign set.
    fn need_positive(&mut self, value: u32, otherwise: Label) {
        let (place, word, is) = (self.home(self.layout.max_depth + 2), self.int(), self.int());
        self.emit.store_double(value, LOCALS, place);
        self.emit.load(I64, word, LOCALS, place);
        self.emit.compare(IntCmpOp::SGe, is, Int::Reg(word), Int::Is(0));
        self.need(is, otherwise);
    }

    /// Rounds to an integer below 2^51, but not to -0.
    fn rounded(&mut self, known: Known, value: u32, strange: Label) -> Operand {
        let (register, is, back) = (self.int(), self.int(), self.double());
        self.emit.double_to_int(register, value);
        self.emit.int_to_double(back, Int::Reg(register));
        match known {
            Known::Floor | Known::Round => {
                self.emit.compare_double(FloatCmpOp::Gt, is, back, value);
                self.emit.int(IntBinOp::Sub, register, Int::Reg(register), Int::Reg(is));
            }
            Known::Ceil => {
                self.emit.compare_double(FloatCmpOp::Lt, is, back, value);
                self.emit.int(IntBinOp::Add, register, Int::Reg(register), Int::Reg(is));
            }
            _ => {}
        }
        if known == Known::Round {
            let (rest, half) = (self.double(), self.double());
            self.emit.int_to_double(back, Int::Reg(register));
            self.emit.double(FloatBinOp::FSub, rest, value, back);
            self.emit.double_constant(half, 0.5);
            self.emit.compare_double(FloatCmpOp::Ge, is, rest, half);
            self.emit.int(IntBinOp::Add, register, Int::Reg(register), Int::Reg(is));
        }
        let (zero, done, word) = (self.emit.label(), self.emit.label(), self.int());
        const LIMIT: i64 = 1 << 51;
        self.emit.int(IntBinOp::Add, word, Int::Reg(register), Int::Is(LIMIT));
        self.emit.compare(IntCmpOp::ULt, is, Int::Reg(word), Int::Is(2 * LIMIT));
        self.need(is, strange);
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(register), Int::Is(0));
        self.emit.branch(is, zero, done);
        self.emit.start(zero);
        // NaN may come out as 0 too.
        self.emit.compare_double(FloatCmpOp::Eq, is, value, value);
        self.need(is, strange);
        self.need_positive(value, strange);
        self.emit.jump(done);
        self.emit.start(done);
        Operand::Whole { register, bits: 51 }
    }

    /// The byte at `index` of the ASCII text at a place.
    fn ascii_at(&mut self, (base, offset): (u32, i16), index: Int, otherwise: Label) -> u32 {
        let (tag, is, size, buffer, byte) = (self.tag_of(base, offset), self.int(), self.int(), self.int(), self.int());
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(tag), Int::Is(tag::STRING));
        self.need(is, otherwise);
        self.emit.load(I32, size, base, offset + 4);
        // Sign extended, an ASCII text's is negative.
        self.emit.compare(IntCmpOp::SLt, is, Int::Reg(size), Int::Is(0));
        self.need(is, otherwise);
        self.emit.int(IntBinOp::And, size, Int::Reg(size), Int::Is(i64::from(!js_str::ASCII)));
        self.emit.compare(IntCmpOp::ULt, is, index, Int::Reg(size));
        self.need(is, otherwise);
        self.emit.load(I64, buffer, base, offset + 8);
        self.emit.int(IntBinOp::Add, buffer, Int::Reg(buffer), index);
        self.emit.load(I8, byte, buffer, js_str::TEXT_AT as i16);
        self.emit.int(IntBinOp::And, byte, Int::Reg(byte), Int::Is(0xff));
        byte
    }

    /// `text[index]` into the place of `object`, with `object` on the stack at `depth` before.
    pub(super) fn read_character(&mut self, object: Operand, key: Operand, depth: usize, slow: Label, done: Label) {
        let Some(place) = self.place(object, depth).filter(|_| self.kinds(object) & STRING != 0 && self.kinds(key) & INT != 0) else {
            return self.emit.jump(slow);
        };
        let index = self.whole_or(key, depth + 1, slow);
        let byte = self.ascii_at(place, index, slow);
        self.forget(object, depth);
        let (buffer, count) = (self.int(), self.int());
        let single = js_str::singles();
        self.emit.int(IntBinOp::Mul, byte, Int::Reg(byte), Int::Is(size_of::<JsStr>() as i64));
        self.emit.int(IntBinOp::Add, byte, Int::Reg(byte), Int::Is(single as i64));
        self.emit.load(I64, buffer, byte, js_str::BUFFER_AT as i16);
        self.emit.load(I32, count, buffer, js_str::HANDLES_AT as i16);
        self.emit.int(IntBinOp::Add, count, Int::Reg(count), Int::Is(1));
        self.emit.int(IntBinOp::Add, byte, Int::Reg(buffer), Int::Is(js_str::HANDLES_AT as i64));
        self.emit.store_part(I32, count, byte);
        let to = self.home(depth);
        let size = i64::from((js_str::ASCII | 1) as i32) << 32;
        self.emit.store(Int::Is(size | tag::STRING), LOCALS, to);
        self.emit.store(Int::Reg(buffer), LOCALS, to + 8);
        self.emit.jump(done);
    }
}

fn possible_ints(compiler: &Compiler<'_>, arguments: &[Operand]) -> bool {
    arguments.iter().all(|argument| compiler.kinds(*argument) & INT != 0 && compiler.kinds(*argument) != DOUBLE)
}

#[cfg(test)]
mod tests {
    #[test]
    fn steady_builtins_are_let_go_when_they_change() {
        let (printed, _) = crate::realm::probe::run(
            "const own = Math.floor, math = Math, out = [];
            const all = [
                [() => { Math.floor = () => 1; }, () => { Math.floor = own; }],
                [() => { delete Math.floor; Object.getPrototypeOf(Math).floor = () => 2; }, () => { delete Object.prototype.floor; math.floor = own; }],
                [() => Object.defineProperty(Math, 'floor', { get: () => () => 3, configurable: true }), () => Object.defineProperty(Math, 'floor', { value: own, writable: true, configurable: true })],
                [() => { globalThis.Math = { floor: () => 4 }; }, () => { globalThis.Math = math; }],
                [() => { Math = { floor: () => 5 }; }, () => { Math = math; }],
                [() => { Reflect.set(Math, 'floor', () => 6); }, () => { Object.assign(Math, { floor: own }); }],
                [() => { Math['flo' + 'or'] = () => 7; }, () => { Math['flo' + 'or'] = own; }],
            ];
            for (const [change, back] of all) {
                const f = new Function('x', 'return Math.floor(x + 0.5);');
                let s = 0;
                for (let i = 0; i < 900; i++) s += f(i);
                change();
                out.push(f(10));
                back();
                out.push(f(10), s);
            }
            const late = new Function('n', 'change', 'let s = 0; for (let i = 0; i < n; i++) { s += Math.floor(i / 2 + (i === 3000 ? change() : 0)); } return s;');
            out.push(late(3003, () => { Math.floor = () => 0; return 0; }));
            Math.floor = own;
            return out.join();",
        );
        assert_eq!(printed, "1,10,404550,2,10,404550,3,10,404550,4,10,404550,5,10,404550,6,10,404550,7,10,404550,2250000");
    }

    #[test]
    fn known_calls_give_what_the_builtins_give() {
        let (printed, _) = crate::realm::probe::run(
            "const names = ['floor', 'ceil', 'trunc', 'round', 'sqrt', 'abs'], out = [];
            const calls = [x => Math.floor(x), x => Math.ceil(x), x => Math.trunc(x), x => Math.round(x), x => Math.sqrt(x), x => Math.abs(x)];
            const two = [(a, b) => Math.min(a, b), (a, b) => Math.max(a, b)], pairs = [Math.min, Math.max];
            const values = [0, -0, 0.5, -0.5, 0.49999999999999994, 1.5, -1.5, 2.5, NaN, Infinity, -Infinity, 1e300, 2 ** 31, -(2 ** 31), 2 ** 52 + 1, 7, -7, '3', null];
            for (let round = 0; round < 60; round++) for (const x of values) {
                calls.forEach((call, at) => { const own = Math[names[at]]; if (!Object.is(call(x), own(x))) out.push(names[at] + x); });
                for (const y of values) two.forEach((call, at) => { const own = pairs[at]; if (!Object.is(call(x, y), own(x, y))) out.push(at + ':' + x + ',' + y); });
            }
            const at = (text, i) => text.charCodeAt(i) + (text[i] ?? '-'), read = [];
            for (let i = 0; i < 900; i++) at('abc', i % 3);
            read.push(at('abc', 1), at('abc', 3), at('h\\u00e9', 1), at('abc', -1), at('abc', 0.5));
            Math.floor = () => 'own';
            return out.length + '|' + read.join() + '|' + calls[0](1.5);",
        );
        assert_eq!(printed, "0|98b,NaN-,233\u{e9},NaN-,97-|own");
    }
}
