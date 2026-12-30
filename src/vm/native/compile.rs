//! Bytecode to MIR.
//!
//! One pass over the instructions with a picture of the operand stack at each: an operand is in
//! its place in memory, still in the local it was read from, a constant, or in a register.
//! Everything is in its place wherever the code may stop or be entered.

mod builtins;

use std::collections::HashMap;

use lamina::mir::{FloatBinOp, FloatCmpOp, IntBinOp, IntCmpOp, Module};
use lamina::runtime::RasRuntime;
use lamina::target::Target;

use super::emit::{Emit, F64, I8, I16, I32, I64, Int, Label};
use super::loops::{Class, Loops};
use super::{Code, Stop, Wrong, helpers};
use crate::runtime::heap::buffers::ElementKind;
use crate::ir::bytecode::{BytecodeChunk, ConstEntry};
use crate::runtime::heap::captures::Captures;
use crate::runtime::heap::layout::{CallSite, ElementSite, GlobalSite, NO_KEYS, function_layout, list_layout, object_layout, table_layout};
use crate::runtime::heap::shapes::{Inherited, Site, WriteSite};
use crate::runtime::{JsStr, Value};

const SIZE: usize = std::mem::size_of::<Value>();
const WORDS: i16 = (SIZE / 8) as i16;
/// Longer functions stay with the interpreter.
const LONGEST: usize = 6_000;
/// Locals and operands must be within reach of a 16-bit offset.
const MOST_SLOTS: usize = 1_200;
/// Registers live in the native frame, which must stay below a page.
const MOST_REGISTERS: u32 = 180;

/// The variants of `Value` by number.
pub(super) mod tag {
    pub const UNDEFINED: i64 = 0;
    pub const NULL: i64 = 1;
    pub const BOOL: i64 = 2;
    pub const INT: i64 = 3;
    pub const NUMBER: i64 = 4;
    pub const SYMBOL: i64 = 5;
    pub const OBJECT: i64 = 6;
    pub const ARRAY: i64 = 7;
    pub const MAP: i64 = 8;
    pub const SET: i64 = 9;
    pub const FUNCTION: i64 = 11;
    pub const DYNAMIC_FUNCTION: i64 = 12;
    pub const BUILTIN: i64 = 13;
    pub const CELL: i64 = 16;
    pub const UNINIT: i64 = 17;
    pub const STRING: i64 = 18;
    pub const BIGINT: i64 = 19;
    pub const LAST: i64 = 21;
}

/// The variants a value may be, as bits.
type Kinds = u32;
const ANY: Kinds = (1 << (tag::LAST + 1)) - 1;
const INT: Kinds = 1 << tag::INT;
const DOUBLE: Kinds = 1 << tag::NUMBER;
const NUMERIC: Kinds = INT | DOUBLE;
const BOOL: Kinds = 1 << tag::BOOL;
const STRING: Kinds = 1 << tag::STRING;
/// Not to be copied or forgotten without the runtime.
const COUNTED: Kinds = ANY & !((1 << tag::STRING) - 1);

const PLAIN: Kinds = ANY & !COUNTED;

const CONTEXT: u32 = 0;
const LOCALS: u32 = 1;
const ENTRY: u32 = 2;
const THIS: u32 = 3;
const CELLS: u32 = 4;
/// Where `new.target` is, in code that reads it.
const TARGET: u32 = 5;
const FIRST_FREE: u32 = 8;

const NEW_TARGET_AT: i16 = std::mem::offset_of!(super::Context, new_target) as i16;
const RETURNING_AT: i16 = std::mem::offset_of!(super::Context, returning) as i16;
const FUEL_AT: i16 = std::mem::offset_of!(super::Context, fuel) as i16;
const THIS_AT: i16 = std::mem::offset_of!(super::Context, this) as i16;
const OBJECTS_AT: i16 = std::mem::offset_of!(super::Context, objects) as i16;
const ARRAYS_AT: i16 = std::mem::offset_of!(super::Context, arrays) as i16;
const HEAP_AT: i16 = std::mem::offset_of!(super::Context, heap) as i16;
const CONSTRUCTS_AT: i16 = std::mem::offset_of!(super::Context, constructs) as i16;
const LEVELS_AT: i16 = std::mem::offset_of!(super::Context, levels) as i16;
const END_AT: i16 = std::mem::offset_of!(super::Context, end) as i16;
const PROGRAM_AT: i16 = std::mem::offset_of!(super::Context, program) as i16;
/// Where a function entered directly has its `this` and itself, from its locals.
const DIRECT_THIS: i16 = -2 * SIZE as i16;
const DIRECT_CALLEE: i16 = -(SIZE as i16);
/// Locals a return lets go of without a call.
const DROPPED_INLINE: usize = 12;
const CELLS_AT: i16 = std::mem::offset_of!(super::Context, cells) as i16;

/// Integers up to here are exact as doubles.
const EXACT_BITS: u32 = 53;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Operand {
    /// In its place on the interpreter's stack.
    Home(Kinds),
    /// Not read out of this local yet.
    Local(usize),
    This,
    Undefined,
    Uninit,
    Null,
    Bool(bool),
    Int(i32),
    Double(f64),
    Object(usize),
    Builtin(u32),
    /// A string of the constant pool.
    Text(usize),
    /// An integer in a register, of at most this many bits and a sign.
    Whole { register: u32, bits: u32 },
    /// A double in a register.
    Real(u32),
    /// 0 or 1 in a register.
    Flag(u32),
}

#[derive(Clone)]
struct State {
    stack: Vec<Operand>,
    /// What each local may be.
    kinds: Vec<Kinds>,
    /// Locals whose value is also a constant or in a register.
    known: Vec<Option<Operand>>,
    /// Known locals with an old uncounted value in memory.
    unsaved: Vec<bool>,
    /// `this` was seen to be an object.
    this_checked: bool,
}

/// What the code does itself when other code enters it.
struct Direct {
    params: usize,
    /// The local of each cell the function captured.
    captures: Vec<usize>,
    reads_this: bool,
    reads_target: bool,
}

impl Direct {
    fn of(chunk: &BytecodeChunk, layout: &Layout) -> Option<Self> {
        let plain = !chunk.is_async && !chunk.is_generator && !chunk.derived_constructor;
        if !plain || chunk.rest_param_index.is_some() || chunk.arguments_slot.is_some() {
            return None;
        }
        let locals = chunk.num_locals as usize;
        let params = (chunk.param_slots as usize).min(locals);
        let captures: Vec<usize> = match chunk.captured_names.is_empty() {
            true => Vec::new(),
            false => chunk.capture_slots.get()?.iter().map(|(_, slot)| *slot as usize).collect(),
        };
        let reads = |wanted: u8| chunk.code.iter().zip(&layout.depth).any(|(op, depth)| *op == wanted && depth.is_some());
        let (reads_this, reads_target) = (reads(0x05), reads(0x67));
        captures.iter().all(|slot| (params..locals).contains(slot)).then_some(Self { params, captures, reads_this, reads_target })
    }
}

struct Exit {
    label: Label,
    pc: usize,
    state: State,
    wrong: Option<Note>,
}

/// A guess that was wrong.
#[derive(Clone, Copy)]
pub(super) enum Note {
    Local(usize),
    /// A read gave no integer.
    Int,
    /// The read at this place gave no number.
    Number(usize),
}

/// An instruction's length, and how many operands it takes and gives.
pub(super) fn shape(code: &[u8], pc: usize) -> Option<(usize, usize, usize)> {
    let byte = |at: usize| code.get(at).map(|byte| *byte as usize);
    Some(match byte(pc)? {
        0x01 | 0x03 => (2, 0, 1),
        0x0f | 0x08 => (3, 0, 1),
        0x47 => (5, 0, 1),
        0x02 | 0x68 => (1, 1, 0),
        0x04 => (2, 1, 0),
        0x09 => (3, 1, 0),
        0x5c => (4, byte(pc + 1)?, 1),
        0x73 => (6, byte(pc + 1)?, 1),
        0x05 | 0x3c | 0x50 | 0x51 | 0x67 | 0x6f => (1, 0, 1),
        0x06 => (1, 1, 2),
        0x07 => (1, 2, 2),
        0x10..=0x17 | 0x19..=0x1c | 0x1e | 0x1f | 0x23..=0x26 | 0x28..=0x2c | 0x54 | 0x5a | 0x6c => (1, 2, 1),
        0x5b => (1, 1, 2),
        0x18 | 0x1d | 0x27 | 0x46 | 0x56 | 0x60 | 0x63 | 0x69..=0x6b | 0x6d | 0x6e | 0x70 | 0x74 | 0x75 => (1, 1, 1),
        0x20 => (1, 0, 0),
        0x21 => (1, 1, 0),
        0x22 => (2, 0, 0),
        0x2d | 0x3a => (3, 0, 0),
        0x30 | 0x32 => (3, 1, 0),
        0x31 => (3, 0, 0),
        0x64 | 0x66 => (5, 1, 0),
        0x65 => (5, 0, 0),
        0x3d => (1, 0, 0),
        0x40 | 0x43 => (3, byte(pc + 2)?, 1),
        0x41 => (3, byte(pc + 2)?, 1),
        0x45 => (4, byte(pc + 3)?, 1),
        0x42 => (2, byte(pc + 1)? + 2, 1),
        0x44 => (2, byte(pc + 1)? + 1, 1),
        op @ 0x4a..=0x4c => {
            let size = 1 << (op - 0x4a);
            let read = match byte(pc + 1 + size)? {
                0x52 => 2,
                0x57 => 3,
                _ => 5,
            };
            (1 + size + read, 0, 1)
        }
        0x71 if byte(pc + 5)? == 2 => (6, 0, 1),
        0x71 => (6, 1, 2),
        0x52 => (2, 1, 1),
        0x57 => (3, 1, 1),
        0x48 => (5, 1, 1),
        0x53 => (2, 2, 1),
        0x58 => (3, 2, 1),
        0x49 => (5, 2, 1),
        0x55 => (1, 3, 1),
        _ => return None,
    })
}

/// Where a jump at `pc` goes when taken.
pub(super) fn target(code: &[u8], pc: usize) -> Option<usize> {
    let (offset, from) = match code[pc] {
        0x30..=0x32 => (i32::from(i16::from_le_bytes(code.get(pc + 1..pc + 3)?.try_into().ok()?)), pc + 3),
        0x64..=0x66 => (i32::from_le_bytes(code.get(pc + 1..pc + 5)?.try_into().ok()?), pc + 5),
        _ => return None,
    };
    from.checked_add_signed(offset as isize).filter(|to| *to < code.len())
}

/// The unsigned operand of `size` bytes at `at`.
pub(super) fn operand(code: &[u8], at: usize, size: usize) -> usize {
    (0..size).fold(0, |value, index| value | usize::from(code[at + index]) << (8 * index))
}

/// Whether the code always stops at this instruction.
fn always_stops(chunk: &BytecodeChunk, pc: usize) -> bool {
    let code = &chunk.code;
    let pushes = |index: usize| match chunk.constants.get(index) {
        Some(ConstEntry::BigInt(_)) | None => true,
        Some(_) => false,
    };
    let named = |index: usize| !matches!(chunk.constants.get(index), Some(ConstEntry::String(_)));
    match code[pc] {
        0x01 => pushes(operand(code, pc + 1, 1)),
        0x0f => pushes(operand(code, pc + 1, 2)),
        0x02..=0x09 | 0x10..=0x15 | 0x17..=0x1f | 0x23..=0x27 | 0x2a | 0x2b | 0x2d | 0x30..=0x32 | 0x50 | 0x51 | 0x5a..=0x5c => false,
        0x54 | 0x55 | 0x64..=0x66 | 0x69..=0x6b | 0x6d | 0x6e | 0x67 | 0x6f | 0x70 | 0x73..=0x75 => false,
        0x52 | 0x53 => named(operand(code, pc + 1, 1)),
        0x57 | 0x58 => named(operand(code, pc + 1, 2)),
        0x48 | 0x49 => named(operand(code, pc + 1, 4)),
        op @ 0x4a..=0x4c => named(operand(code, pc + 1, 1 << (op - 0x4a))),
        0x71 => named(operand(code, pc + 1, 4)),
        0x3d => !matches!(code.get(pc + 1), Some(0x53 | 0x58 | 0x49)) || always_stops(chunk, pc + 1),
        op @ (0x41 | 0x45) => !helpers::private_access().contains(&(operand(code, pc + 1, if op == 0x41 { 1 } else { 2 }) as u32)),
        _ => true,
    }
}

struct Layout {
    /// Operands on the stack before each reachable instruction.
    depth: Vec<Option<u32>>,
    /// How many ways lead to an instruction; one that begins a block has any number but one,
    /// or is jumped to.
    ways: Vec<u32>,
    jumped_to: Vec<bool>,
    entries: Vec<usize>,
    /// Calls that run inline, with which of `builtins::KNOWN` each is.
    inline: Vec<(usize, usize)>,
    steady: Vec<builtins::Steady>,
    max_depth: usize,
}

fn layout(chunk: &BytecodeChunk) -> Option<Layout> {
    let code = &chunk.code;
    let mut found = Layout {
        depth: vec![None; code.len()],
        ways: vec![0; code.len()],
        jumped_to: vec![false; code.len()],
        entries: vec![0],
        inline: Vec::new(),
        steady: Vec::new(),
        max_depth: 0,
    };
    let mut work: Vec<(usize, u32)> = vec![(0, 0)];
    for handler in &chunk.handlers {
        let pc = handler.handler_pc as usize;
        if pc < code.len() {
            work.push((pc, 0));
            found.entries.push(pc);
        }
    }
    for (pc, _) in &work {
        found.ways[*pc] += 1;
    }
    while let Some((pc, depth)) = work.pop() {
        match found.depth[pc] {
            Some(known) if known == depth => continue,
            Some(_) => return None,
            None => found.depth[pc] = Some(depth),
        }
        let Some((length, takes, gives)) = shape(code, pc) else { continue };
        let after = (depth as usize).checked_sub(takes)? + gives;
        found.max_depth = found.max_depth.max(after).max(depth as usize);
        let next = pc + length;
        let mut way = |to: usize, jump: bool| {
            found.ways[to] += 1;
            found.jumped_to[to] |= jump;
            work.push((to, after as u32));
        };
        if let Some(to) = target(code, pc) {
            way(to, true);
            if to <= pc {
                found.entries.push(to);
            }
        }
        if next < code.len() && !matches!(code[pc], 0x20 | 0x21 | 0x31 | 0x65) {
            way(next, false);
        }
        if next < code.len() && (always_stops(chunk, pc) && !matches!(code[pc], 0x20 | 0x21)) {
            found.entries.push(next);
        }
    }
    found.entries.retain(|pc| found.depth[*pc].is_some());
    found.entries.sort_unstable();
    found.entries.dedup();
    Some(found)
}

struct Compiler<'a> {
    chunk: &'a BytecodeChunk,
    constants: &'a [Value],
    layout: Layout,
    emit: Emit,
    state: State,
    locals: usize,
    /// Locals that may live in a capture cell.
    shared: Vec<bool>,
    labels: HashMap<usize, Label>,
    /// What is known where a block begins, from the jumps there so far.
    waiting: HashMap<usize, State>,
    exits: Vec<Exit>,
    loops: Loops,
    wrong: &'a Wrong,
    /// Entries that load registers first.
    stubs: HashMap<usize, Label>,
    sites: super::Sites,
    pc: usize,
    /// The way out of the running instruction as it started.
    way_out: Option<Label>,
    /// How the code can be entered from other code, if it can.
    direct: Option<Direct>,
    /// The instruction before was a `Dup`, straight above this one.
    after_dup: bool,
    /// Where the next write goes when it cannot define the property it is to define.
    defining: Option<Label>,
    /// Registers in use by the state when the instruction started, and taken since.
    ints_taken: Vec<bool>,
    doubles_taken: Vec<bool>,
}

pub(super) fn compile(
    chunk: &BytecodeChunk,
    captured: &dyn Fn(&ConstEntry) -> Option<Box<[crate::runtime::JsStr]>>,
    values: &[Value],
    heap: &crate::runtime::Heap,
    wrong: Box<Wrong>,
) -> Option<Code> {
    let locals = chunk.num_locals as usize;
    if chunk.code.is_empty()
        || chunk.code.len() > LONGEST
        || !chunk.eval_scopes.is_empty()
        || (chunk.arguments_slot.is_some() && !chunk.mapped_arguments_slots.is_empty())
    {
        super::log(|| format!("{} bytes, eval {}, arguments {:?}", chunk.code.len(), !chunk.eval_scopes.is_empty(), chunk.arguments_slot));
        return None;
    }
    let Some(mut layout) = layout(chunk).filter(|layout| locals + layout.max_depth + 2 <= MOST_SLOTS) else {
        super::log(|| "the stack's depth is not fixed".to_string());
        return None;
    };
    builtins::find_inline(chunk, &mut layout, heap, &wrong);
    let mut shared = vec![false; locals];
    let inner = chunk.constants.iter().filter_map(captured).flatten();
    for name in inner.chain(chunk.captured_names.iter().cloned()) {
        if let Some(slot) = chunk.slot_named(&name)
            && let Some(shared) = shared.get_mut(slot as usize)
        {
            *shared = true;
        }
    }
    let constants: Box<[Value]> = chunk
        .constants
        .iter()
        .map(|constant| match constant {
            ConstEntry::String(text) => Value::String(text.clone()),
            _ => Value::Undefined,
        })
        .collect();
    let max_depth = layout.max_depth;
    let loops = Loops::find(chunk, &layout.depth, &shared, values, &wrong.levels());
    let direct = Direct::of(chunk, &layout);
    let is_direct = direct.is_some();
    let reads_target = direct.as_ref().is_some_and(|direct| direct.reads_target);
    let entries: Vec<(u32, u32)> = layout.entries.iter().map(|pc| (*pc as u32, layout.depth[*pc].unwrap_or(0))).collect();
    let mut labels = Emit::new(&[], Label(0));
    let first = labels.label();
    let mut emit = Emit::new(&[CONTEXT, LOCALS, ENTRY], first);
    emit.label();
    let compiler = Compiler {
        chunk,
        constants: &constants,
        layout,
        emit,
        state: State { stack: Vec::new(), kinds: Vec::new(), known: Vec::new(), unsaved: Vec::new(), this_checked: false },
        locals,
        shared,
        labels: HashMap::new(),
        waiting: HashMap::new(),
        exits: Vec::new(),
        loops,
        wrong: &wrong,
        stubs: HashMap::new(),
        sites: super::Sites::default(),
        pc: 0,
        way_out: None,
        direct,
        after_dup: false,
        defining: None,
        ints_taken: Vec::new(),
        doubles_taken: Vec::new(),
    };
    let Some((function, sites)) = compiler.run(first) else {
        super::log(|| "no picture of the stack".to_string());
        return None;
    };
    let mut module = Module::new("native");
    module.add_function(function);
    let host = Target::detect_host().ok()?;
    // Straight to the encoder: to it a register is 64 bits of whatever was last put there, and the
    // code counts on that, where Lamina's own checks want one type for each.
    let memory = match RasRuntime::new(host.architecture, host.operating_system).compile_to_memory(&module) {
        Ok(memory) => memory,
        Err(error) => {
            super::log(|| error.to_string());
            debug_assert!(false, "native code: {error}");
            return None;
        }
    };
    // SAFETY: the function was built with exactly this signature.
    let entry = unsafe { std::mem::transmute::<*const u8, super::Entry>(memory.code_start()) };
    let plain = !chunk.is_async && !chunk.is_generator && chunk.rest_param_index.is_none() && chunk.arguments_slot.is_none();
    Some(Code {
        _memory: memory,
        _sites: sites,
        entry,
        entries,
        max_depth: max_depth + 2,
        num_locals: locals,
        params: (chunk.param_slots as usize).min(locals),
        captures: !chunk.captured_names.is_empty(),
        direct: is_direct,
        reads_target,
        plain_call: plain && !chunk.class_constructor,
        plain_construct: plain && !chunk.no_construct && !chunk.derived_constructor,
        _constants: constants,
        wrong,
        door: std::rc::Rc::default(),
    })
}

fn local_at(slot: usize) -> i16 {
    (slot * SIZE) as i16
}

impl Compiler<'_> {
    fn unknown(&self, depth: usize) -> State {
        State {
            stack: vec![Operand::Home(ANY); depth],
            kinds: vec![ANY; self.locals],
            known: vec![None; self.locals],
            unsaved: vec![false; self.locals],
            this_checked: false,
        }
    }

    fn stub_at(&mut self, pc: usize) -> Label {
        if self.loops.carried(pc).is_empty() && self.loops.spent(pc).is_empty() {
            return self.label_at(pc);
        }
        if let Some(label) = self.stubs.get(&pc) {
            return *label;
        }
        let label = self.emit.label();
        self.stubs.insert(pc, label);
        label
    }

    fn register_of(&self, slot: usize) -> Option<Operand> {
        self.loops.homes[slot].map(|(at, class)| match class {
            Class::Int => Operand::Whole { register: FIRST_FREE + at, bits: 31 },
            Class::Real => Operand::Real(FIRST_FREE + at),
        })
    }

    fn label_at(&mut self, pc: usize) -> Label {
        if let Some(label) = self.labels.get(&pc) {
            return *label;
        }
        let label = self.emit.label();
        self.labels.insert(pc, label);
        label
    }

    fn is_entry(&self, pc: usize) -> bool {
        self.layout.entries.binary_search(&pc).is_ok()
    }

    fn run(mut self, first: Label) -> Option<(lamina::mir::Function, super::Sites)> {
        self.emit.start(first);
        self.emit.load(I64, CELLS, CONTEXT, CELLS_AT);
        if let Some(direct) = self.direct.take() {
            let (inner, outer) = (self.emit.label(), self.emit.label());
            let is = self.int();
            self.emit.compare(IntCmpOp::SLt, is, Int::Reg(ENTRY), Int::Is(0));
            self.emit.branch(is, inner, outer);
            self.emit.start(inner);
            self.make_frame(&direct);
            self.direct = Some(direct);
            self.emit.start(outer);
            self.take_registers();
        }
        self.emit.load(I64, THIS, CONTEXT, THIS_AT);
        self.emit.load(I64, TARGET, CONTEXT, NEW_TARGET_AT);
        let entries = self.layout.entries.clone();
        self.enter_among(&entries);
        // `running`: the code before falls through to here.
        let mut running = false;
        let mut pc = 0;
        while pc < self.chunk.code.len() {
            let Some(depth) = self.layout.depth[pc] else {
                running = false;
                pc += shape(&self.chunk.code, pc).map_or(1, |shape| shape.0);
                continue;
            };
            if self.is_entry(pc) {
                if running {
                    self.go(pc);
                }
                let label = self.label_at(pc);
                self.emit.start(label);
                self.state = self.unknown(depth as usize);
                let unsaved = running || self.layout.jumped_to[pc];
                for slot in self.loops.carried(pc) {
                    self.carry(slot);
                    self.state.unsaved[slot] = unsaved;
                }
                for slot in self.loops.spent(pc) {
                    self.state.kinds[slot] = PLAIN;
                }
            } else if self.layout.jumped_to[pc] || !running {
                if running {
                    self.go(pc);
                }
                let label = self.label_at(pc);
                self.emit.start(label);
                self.state = self.waiting.remove(&pc)?;
            }
            self.pc = pc;
            let (length, _, _) = shape(&self.chunk.code, pc)?;
            running = self.instruction(pc + length)?;
            self.after_dup = self.chunk.code[pc] == 0x06;
            pc += length;
        }
        if running {
            // Off the end of the code: the interpreter knows what that means.
            self.settle_all();
            self.save();
            self.stop(Stop::Interpret, pc, self.state.stack.len());
        }
        let mut stubs: Vec<(usize, Label)> = self.stubs.iter().map(|(pc, label)| (*pc, *label)).collect();
        stubs.sort_unstable_by_key(|(pc, _)| *pc);
        for (pc, stub) in stubs {
            self.emit.start(stub);
            self.state = self.unknown(self.layout.depth[pc]? as usize);
            self.take_registers();
            self.meet(pc, pc);
            let label = self.label_at(pc);
            self.emit.jump(label);
        }
        for exit in std::mem::take(&mut self.exits) {
            self.emit.start(exit.label);
            self.state = exit.state;
            self.take_registers();
            for depth in 0..self.state.stack.len() {
                self.settle(self.state.stack[depth], depth);
            }
            self.save();
            if let Some(note) = exit.wrong {
                let done = self.int();
                let (kind, at) = match note {
                    Note::Local(slot) => (0, slot),
                    Note::Int => (1, 0),
                    Note::Number(pc) => (2, pc),
                };
                let wrong = self.wrong as *const Wrong as i64;
                self.emit.call(helpers::note_wrong as *const () as usize, &[Int::Is(wrong), Int::Is(kind), Int::Is(at as i64)], done);
            }
            self.stop(Stop::Interpret, exit.pc, self.state.stack.len());
        }
        Some((self.emit.finish(), self.sites))
    }

    /// Jumps to the entry whose pc was asked for.
    fn enter_among(&mut self, entries: &[usize]) {
        if let [only] = entries {
            let label = self.stub_at(*only);
            self.emit.jump(label);
            return;
        }
        let (low, high) = entries.split_at(entries.len() / 2);
        let (below, above) = (self.emit.label(), self.emit.label());
        self.emit.compare(IntCmpOp::SLt, FIRST_FREE, Int::Reg(ENTRY), Int::Is(high[0] as i64));
        self.emit.branch(FIRST_FREE, below, above);
        self.emit.start(below);
        self.enter_among(low);
        self.emit.start(above);
        self.enter_among(high);
    }

    /// Loads the word `at` bytes into the heap.
    fn heap_word(&mut self, at: usize) -> u32 {
        let word = self.int();
        self.emit.load(I64, word, CONTEXT, HEAP_AT);
        self.emit.int(IntBinOp::Add, word, Int::Reg(word), Int::Is(at as i64));
        self.emit.load(I64, word, word, 0);
        word
    }

    /// The beginning of the function for other code, which left it `this`, the function and the
    /// arguments, as many as the entry says.
    fn make_frame(&mut self, direct: &Direct) {
        let refuse = self.emit.label();
        let (levels, fuel, is) = (self.int(), self.int(), self.int());
        self.emit.load(I64, levels, CONTEXT, LEVELS_AT);
        self.emit.compare(IntCmpOp::SGt, is, Int::Reg(levels), Int::Is(0));
        self.need(is, refuse);
        self.emit.load(I64, fuel, CONTEXT, FUEL_AT);
        self.emit.compare(IntCmpOp::SGt, is, Int::Reg(fuel), Int::Is(1));
        self.need(is, refuse);
        let (end, room) = (self.int(), self.int());
        self.emit.load(I64, end, CONTEXT, END_AT);
        let needed = (self.locals + self.layout.max_depth + 2) * SIZE;
        self.emit.int(IntBinOp::Add, room, Int::Reg(LOCALS), Int::Is(needed as i64));
        self.emit.compare(IntCmpOp::ULe, is, Int::Reg(room), Int::Reg(end));
        self.need(is, refuse);
        if !direct.captures.is_empty() {
            let layout = function_layout();
            self.emit.load(I8, room, LOCALS, DIRECT_CALLEE);
            self.emit.compare(IntCmpOp::Eq, is, Int::Reg(room), Int::Is(tag::DYNAMIC_FUNCTION));
            self.need(is, refuse);
            let (cells, count, cell) = (self.heap_word(layout.captures), self.int(), self.int());
            self.emit.load(I64, count, LOCALS, DIRECT_CALLEE + 8);
            self.emit.int(IntBinOp::Shl, count, Int::Reg(count), Int::Is(4));
            self.emit.int(IntBinOp::Add, cells, Int::Reg(cells), Int::Reg(count));
            self.emit.load(I32, count, cells, Captures::COUNT_AT as i16);
            self.emit.compare(IntCmpOp::Eq, is, Int::Reg(count), Int::Is(direct.captures.len() as i64));
            self.need(is, refuse);
            let near = direct.captures.len() <= Captures::NEAR;
            if !near {
                self.emit.load(I64, cells, cells, Captures::FAR_AT as i16);
            }
            let from = if near { Captures::NEAR_AT } else { 0 };
            for (index, slot) in direct.captures.iter().enumerate() {
                self.emit.load(I32, cell, cells, (from + 4 * index) as i16);
                self.emit.store(Int::Is(tag::CELL), LOCALS, local_at(*slot));
                self.emit.store(Int::Reg(cell), LOCALS, local_at(*slot) + 8);
            }
        }
        self.emit.int(IntBinOp::Sub, levels, Int::Reg(levels), Int::Is(1));
        self.emit.store(Int::Reg(levels), CONTEXT, LEVELS_AT);
        self.emit.int(IntBinOp::Sub, fuel, Int::Reg(fuel), Int::Is(1));
        self.emit.store(Int::Reg(fuel), CONTEXT, FUEL_AT);
        for slot in (direct.params..self.locals).filter(|slot| !direct.captures.contains(slot)) {
            self.emit.store(Int::Is(tag::UNDEFINED), LOCALS, local_at(slot));
        }
        let given = self.emit.label();
        for slot in (0..direct.params).rev() {
            // The entry is one less than minus the arguments.
            let missing = self.emit.label();
            self.emit.compare(IntCmpOp::SLt, is, Int::Reg(ENTRY), Int::Is(-1 - slot as i64));
            self.emit.branch(is, given, missing);
            self.emit.start(missing);
            self.emit.store(Int::Is(tag::UNDEFINED), LOCALS, local_at(slot));
        }
        self.emit.jump(given);
        self.emit.start(given);
        self.emit.int(IntBinOp::Add, THIS, Int::Reg(LOCALS), Int::Is(DIRECT_THIS.into()));
        if direct.reads_target {
            let (constructs, begun) = (self.emit.label(), self.emit.label());
            self.emit.load(I64, is, CONTEXT, CONSTRUCTS_AT);
            self.emit.copy(TARGET, Int::Is(&raw const *super::NOTHING as i64));
            self.emit.branch(is, constructs, begun);
            self.emit.start(constructs);
            self.emit.store(Int::Is(0), CONTEXT, CONSTRUCTS_AT);
            self.emit.int(IntBinOp::Add, TARGET, Int::Reg(LOCALS), Int::Is(DIRECT_CALLEE.into()));
            self.emit.jump(begun);
            self.emit.start(begun);
        }
        let begin = self.stub_at(0);
        if direct.reads_this && !self.chunk.is_strict {
            let none = self.emit.label();
            let tag = self.tag_of(THIS, 0);
            self.emit.compare(IntCmpOp::SGt, is, Int::Reg(tag), Int::Is(tag::NULL));
            self.emit.branch(is, begin, none);
            self.emit.start(none);
            self.emit.call(helpers::global_this as *const () as usize, &[Int::Reg(CONTEXT), Int::Reg(THIS)], is);
        }
        self.emit.jump(begin);
        self.emit.start(refuse);
        self.emit.ret(Int::Is(super::UNENTERED));
    }

    /// Returns to the code that entered the function, if some did: the value goes where `this` was.
    fn leave(&mut self) {
        if self.direct.is_none() {
            return;
        }
        let (inner, outer) = (self.emit.label(), self.emit.label());
        let is = self.int();
        self.emit.compare(IntCmpOp::SLt, is, Int::Reg(ENTRY), Int::Is(0));
        self.emit.branch(is, inner, outer);
        self.emit.start(inner);
        let to = (LOCALS, DIRECT_THIS);
        let under = self.state.stack.len().saturating_sub(1);
        let value = self.state.stack.last().copied().unwrap_or(Operand::Undefined);
        if value != Operand::This {
            self.drop_value(to.0, to.1, ANY);
        }
        match value {
            Operand::This => {}
            Operand::Home(_) => self.copy_bytes((LOCALS, self.home(under)), to),
            Operand::Local(slot) => self.copy_value((LOCALS, local_at(slot)), to, self.state.kinds[slot]),
            _ => self.store(value, to.0, to.1),
        }
        for depth in 0..under {
            self.forget(self.state.stack[depth], depth);
        }
        let counted: Vec<usize> = (0..self.locals).filter(|slot| self.state.kinds[*slot] & COUNTED != 0).collect();
        if counted.len() > DROPPED_INLINE {
            self.emit.call(helpers::drop_all as *const () as usize, &[Int::Reg(LOCALS), Int::Is(self.locals as i64)], is);
        } else {
            for slot in counted {
                self.drop_value(LOCALS, local_at(slot), self.state.kinds[slot]);
            }
        }
        let levels = self.int();
        self.emit.load(I64, levels, CONTEXT, LEVELS_AT);
        self.emit.int(IntBinOp::Add, levels, Int::Reg(levels), Int::Is(1));
        self.emit.store(Int::Reg(levels), CONTEXT, LEVELS_AT);
        self.emit.ret(Int::Is(super::RETURNED));
        self.emit.start(outer);
    }

    fn stop(&mut self, why: Stop, pc: usize, depth: usize) {
        let why = match why {
            Stop::Interpret => 0,
            Stop::Fuel => 1,
            Stop::Call => 2,
            Stop::Return => 3i64,
            Stop::Nested => 4,
        };
        self.emit.ret(Int::Is(why << 56 | (depth as i64) << 32 | pc as i64));
    }

    // ---- Registers ----

    /// Notes the registers the state uses; the instruction takes others.
    fn take_registers(&mut self) {
        self.ints_taken.clear();
        self.doubles_taken.clear();
        self.ints_taken.resize(self.loops.ints as usize, true);
        self.doubles_taken.resize(self.loops.doubles as usize, true);
        let mut taken = |list: &mut Vec<bool>, register: u32| {
            let at = (register - FIRST_FREE) as usize;
            if list.len() <= at {
                list.resize(at + 1, false);
            }
            list[at] = true;
        };
        for operand in self.state.stack.iter().chain(self.state.known.iter().flatten()) {
            match operand {
                Operand::Whole { register, .. } | Operand::Flag(register) => taken(&mut self.ints_taken, *register),
                Operand::Real(register) => taken(&mut self.doubles_taken, *register),
                _ => {}
            }
        }
    }

    fn free(list: &mut Vec<bool>) -> u32 {
        let at = list.iter().position(|taken| !taken).unwrap_or(list.len());
        if at == list.len() {
            list.push(false);
        }
        list[at] = true;
        FIRST_FREE + at as u32
    }

    fn int(&mut self) -> u32 {
        Self::free(&mut self.ints_taken)
    }

    fn double(&mut self) -> u32 {
        Self::free(&mut self.doubles_taken)
    }

    // ---- Operands ----

    fn kinds(&self, operand: Operand) -> Kinds {
        match operand {
            Operand::Home(kinds) => kinds,
            Operand::Local(slot) => self.state.kinds[slot],
            Operand::This => ANY & !COUNTED & !NUMERIC & !BOOL,
            Operand::Undefined => 1 << tag::UNDEFINED,
            Operand::Uninit => 1 << tag::UNINIT,
            Operand::Null => 1 << tag::NULL,
            Operand::Object(_) => 1 << tag::OBJECT,
            Operand::Builtin(_) => 1 << tag::BUILTIN,
            Operand::Bool(_) | Operand::Flag(_) => BOOL,
            Operand::Int(_) => INT,
            Operand::Double(_) | Operand::Real(_) => DOUBLE,
            Operand::Text(_) => STRING,
            Operand::Whole { bits, .. } => if bits <= 31 { INT } else { NUMERIC },
        }
    }

    fn home(&self, depth: usize) -> i16 {
        local_at(self.locals + depth)
    }

    /// Where the operand is in memory, unless it is a constant or in a register.
    fn place(&self, operand: Operand, depth: usize) -> Option<(u32, i16)> {
        match operand {
            Operand::Home(_) => Some((LOCALS, self.home(depth))),
            Operand::Local(slot) => Some((LOCALS, local_at(slot))),
            Operand::This => Some((THIS, 0)),
            _ => None,
        }
    }

    fn address(&mut self, base: u32, offset: i16) -> Int {
        if offset == 0 {
            return Int::Reg(base);
        }
        let register = self.int();
        self.emit.int(IntBinOp::Add, register, Int::Reg(base), Int::Is(i64::from(offset)));
        Int::Reg(register)
    }

    /// The operand's address, putting it in its place first when it has none.
    fn pointer(&mut self, operand: Operand, depth: usize) -> Int {
        if let Operand::Text(index) = operand {
            return Int::Is(&raw const self.constants[index] as i64);
        }
        let (base, offset) = match self.place(operand, depth) {
            Some(place) => place,
            None => {
                self.settle(operand, depth);
                (LOCALS, self.home(depth))
            }
        };
        self.address(base, offset)
    }

    fn tag_of(&mut self, base: u32, offset: i16) -> u32 {
        let register = self.int();
        self.emit.load(I8, register, base, offset);
        register
    }

    fn store_int(&mut self, value: Int, base: u32, offset: i16) {
        let word = self.int();
        self.emit.int(IntBinOp::Shl, word, value, Int::Is(32));
        self.emit.int(IntBinOp::Or, word, Int::Reg(word), Int::Is(tag::INT));
        self.emit.store(Int::Reg(word), base, offset);
    }

    fn store_double(&mut self, value: u32, base: u32, offset: i16) {
        self.emit.store(Int::Is(tag::NUMBER), base, offset);
        self.emit.store_double(value, base, offset + 8);
    }

    /// Writes a constant or a register's value as a `Value`.
    fn store(&mut self, operand: Operand, base: u32, offset: i16) {
        match operand {
            Operand::Undefined => self.emit.store(Int::Is(tag::UNDEFINED), base, offset),
            Operand::Uninit => self.emit.store(Int::Is(tag::UNINIT), base, offset),
            Operand::Null => self.emit.store(Int::Is(tag::NULL), base, offset),
            Operand::Object(id) => {
                self.emit.store(Int::Is(tag::OBJECT), base, offset);
                self.emit.store(Int::Is(id as i64), base, offset + 8);
            }
            Operand::Builtin(id) => self.emit.store(Int::Is(i64::from(id) << 32 | tag::BUILTIN), base, offset),
            Operand::Bool(value) => self.emit.store(Int::Is(tag::BOOL | i64::from(value) << 8), base, offset),
            Operand::Int(value) => self.emit.store(Int::Is(i64::from(value) << 32 | tag::INT), base, offset),
            Operand::Double(value) => {
                self.emit.store(Int::Is(tag::NUMBER), base, offset);
                self.emit.store(Int::Is(value.to_bits() as i64), base, offset + 8);
            }
            Operand::Text(index) => {
                let to = self.address(base, offset);
                self.clone_from(Int::Is(&raw const self.constants[index] as i64), to);
            }
            Operand::Whole { register, bits } if bits <= 31 => self.store_int(Int::Reg(register), base, offset),
            Operand::Whole { register, .. } => {
                let (small, large, done) = (self.emit.label(), self.emit.label(), self.emit.label());
                let (low, same) = (self.int(), self.int());
                self.emit.wrap_int(low, Int::Reg(register));
                self.emit.compare(IntCmpOp::Eq, same, Int::Reg(low), Int::Reg(register));
                self.emit.branch(same, small, large);
                self.emit.start(small);
                self.store_int(Int::Reg(register), base, offset);
                self.emit.jump(done);
                self.emit.start(large);
                let value = self.double();
                self.emit.int_to_double(value, Int::Reg(register));
                self.store_double(value, base, offset);
                self.emit.jump(done);
                self.emit.start(done);
            }
            Operand::Real(register) => self.store_double(register, base, offset),
            Operand::Flag(register) => {
                let word = self.int();
                self.emit.int(IntBinOp::Shl, word, Int::Reg(register), Int::Is(8));
                self.emit.int(IntBinOp::Or, word, Int::Reg(word), Int::Is(tag::BOOL));
                self.emit.store(Int::Reg(word), base, offset);
            }
            Operand::Home(_) | Operand::Local(_) | Operand::This => {}
        }
    }

    fn clone_from(&mut self, from: Int, to: Int) {
        let done = self.int();
        self.emit.call(helpers::clone_value as *const () as usize, &[from, to], done);
    }

    /// Moves a value's bytes. The payload of what needs no counting is in the first two words.
    fn copy_bytes(&mut self, from: (u32, i16), to: (u32, i16)) {
        let word = self.int();
        for index in 0..WORDS {
            self.emit.load(I64, word, from.0, from.1 + 8 * index);
            self.emit.store(Int::Reg(word), to.0, to.1 + 8 * index);
        }
    }

    /// Copies a value that stays where it is, too.
    fn copy_value(&mut self, from: (u32, i16), to: (u32, i16), kinds: Kinds) {
        if kinds & COUNTED == 0 {
            self.copy_bytes(from, to);
            return;
        }
        let (plain, counted, done) = (self.emit.label(), self.emit.label(), self.emit.label());
        let tag = self.tag_of(from.0, from.1);
        let small = self.int();
        self.emit.compare(IntCmpOp::SLt, small, Int::Reg(tag), Int::Is(tag::STRING));
        self.emit.branch(small, plain, counted);
        self.emit.start(plain);
        self.copy_bytes(from, to);
        self.emit.jump(done);
        self.emit.start(counted);
        let (source, place) = (self.address(from.0, from.1), self.address(to.0, to.1));
        self.clone_from(source, place);
        self.emit.jump(done);
        self.emit.start(done);
    }

    /// Lets go of the value at a place nothing reads any more.
    fn drop_value(&mut self, base: u32, offset: i16, kinds: Kinds) {
        if kinds & COUNTED == 0 {
            return;
        }
        let (counted, done) = (self.emit.label(), self.emit.label());
        let tag = self.tag_of(base, offset);
        let large = self.int();
        self.emit.compare(IntCmpOp::SGe, large, Int::Reg(tag), Int::Is(tag::STRING));
        self.emit.branch(large, counted, done);
        self.emit.start(counted);
        let place = self.address(base, offset);
        self.emit.call(helpers::drop_value as *const () as usize, &[place], large);
        self.emit.jump(done);
        self.emit.start(done);
    }

    /// Lets go of a popped operand.
    fn forget(&mut self, operand: Operand, depth: usize) {
        if let Operand::Home(kinds) = operand {
            self.drop_value(LOCALS, self.home(depth), kinds);
        }
    }

    /// Writes an operand to its place. The picture of the stack is the caller's to change.
    fn settle(&mut self, operand: Operand, depth: usize) {
        let home = (LOCALS, self.home(depth));
        match operand {
            Operand::Home(_) => {}
            Operand::Local(slot) => self.copy_value((LOCALS, local_at(slot)), home, self.state.kinds[slot]),
            Operand::This => self.copy_bytes((THIS, 0), home),
            _ => self.store(operand, home.0, home.1),
        }
    }

    fn settle_at(&mut self, depth: usize) {
        let operand = self.state.stack[depth];
        let kinds = self.kinds(operand);
        self.settle(operand, depth);
        self.state.stack[depth] = Operand::Home(kinds);
    }

    fn settle_all(&mut self) {
        for depth in 0..self.state.stack.len() {
            self.settle_at(depth);
        }
    }

    fn pop(&mut self) -> Option<Operand> {
        self.state.stack.pop()
    }

    fn push(&mut self, operand: Operand) {
        self.state.stack.push(operand);
    }

    // ---- Locals in registers ----

    fn carry(&mut self, slot: usize) {
        let register = self.register_of(slot);
        self.state.known[slot] = register;
        self.state.kinds[slot] = if matches!(register, Some(Operand::Real(_))) { DOUBLE } else { INT };
    }

    fn save(&mut self) {
        for slot in 0..self.locals {
            self.save_one(slot);
        }
    }

    fn save_one(&mut self, slot: usize) {
        if std::mem::take(&mut self.state.unsaved[slot])
            && let Some(value) = self.state.known[slot]
        {
            self.store(value, LOCALS, local_at(slot));
        }
    }

    /// Puts locals where `to` has them, or stops at `resume`. Operands must be settled.
    fn meet(&mut self, to: usize, resume: usize) {
        let carried = self.loops.carried(to);
        let mut moves: Vec<(usize, Operand)> = Vec::new();
        for &slot in &carried {
            let Some(home) = self.register_of(slot) else { continue };
            let value = self.state.known[slot].unwrap_or(Operand::Local(slot));
            if value == home {
                continue;
            }
            let wrong = self.emit.label();
            self.exits.push(Exit { label: wrong, pc: resume, state: self.state.clone(), wrong: Some(Note::Local(slot)) });
            let is_reserved = |register: u32, count: u32| register < FIRST_FREE + count;
            let from = match home {
                Operand::Real(_) => {
                    let mut from = self.real(value, 0, wrong);
                    if is_reserved(from, self.loops.doubles) {
                        let copy = self.double();
                        self.emit.copy_double(copy, from);
                        from = copy;
                    }
                    Operand::Real(from)
                }
                _ => match self.small(value, wrong) {
                    Int::Is(value) => Operand::Int(value as i32),
                    Int::Reg(mut from) => {
                        if is_reserved(from, self.loops.ints) {
                            let copy = self.int();
                            self.emit.copy(copy, Int::Reg(from));
                            from = copy;
                        }
                        Operand::Whole { register: from, bits: 31 }
                    }
                },
            };
            moves.push((slot, from));
        }
        for slot in 0..self.locals {
            if carried.binary_search(&slot).is_ok() {
                continue;
            }
            if self.loops.is_live(to, slot) {
                self.save_one(slot);
            } else if std::mem::take(&mut self.state.unsaved[slot]) {
                self.state.kinds[slot] = PLAIN;
            }
            self.state.known[slot] = None;
        }
        for slot in self.loops.spent(to) {
            if self.state.kinds[slot] & COUNTED != 0 {
                self.clear(slot);
            }
        }
        for (slot, from) in moves {
            match (self.register_of(slot), from) {
                (Some(Operand::Real(to)), Operand::Real(from)) => self.emit.copy_double(to, from),
                (Some(Operand::Whole { register, .. }), Operand::Int(value)) => self.emit.copy(register, Int::Is(i64::from(value))),
                (Some(Operand::Whole { register, .. }), Operand::Whole { register: from, .. }) => self.emit.copy(register, Int::Reg(from)),
                _ => {}
            }
        }
        for slot in carried {
            self.carry(slot);
        }
    }

    fn clear(&mut self, slot: usize) {
        let (counted, done) = (self.emit.label(), self.emit.label());
        let tag = self.tag_of(LOCALS, local_at(slot));
        let large = self.int();
        self.emit.compare(IntCmpOp::SGe, large, Int::Reg(tag), Int::Is(tag::STRING));
        self.emit.branch(large, counted, done);
        self.emit.start(counted);
        let place = self.address(LOCALS, local_at(slot));
        self.emit.call(helpers::drop_value as *const () as usize, &[place], large);
        self.emit.store(Int::Is(tag::UNDEFINED), LOCALS, local_at(slot));
        self.emit.jump(done);
        self.emit.start(done);
        self.state.kinds[slot] = PLAIN;
    }

    /// The operand as an i32, or goes to `otherwise`.
    fn small(&mut self, operand: Operand, otherwise: Label) -> Int {
        match operand {
            Operand::Whole { register, bits: 32.. } => {
                let (low, same) = (self.int(), self.int());
                self.emit.wrap_int(low, Int::Reg(register));
                self.emit.compare(IntCmpOp::Eq, same, Int::Reg(low), Int::Reg(register));
                self.need(same, otherwise);
                Int::Reg(low)
            }
            _ => self.whole_or(operand, 0, otherwise),
        }
    }

    /// The carried local that gets the value on top, straight or through a temporary.
    fn stored_next(&self, mut next: usize) -> Option<(usize, Class)> {
        let code = &self.chunk.code;
        let local = |at: usize, short: u8, long: u8| match *code.get(at)? {
            op if op == short => Some((operand(code, at + 1, 1), at + 2)),
            op if op == long => Some((operand(code, at + 1, 2), at + 3)),
            _ => None,
        };
        for _ in 0..2 {
            let (slot, after) = local(next, 0x04, 0x09).filter(|_| !self.layout.jumped_to[next])?;
            if let Some((_, class)) = *self.loops.homes.get(slot)?
                && self.loops.is_carried(self.pc, slot)
            {
                return Some((slot, class));
            }
            let (again, stored) = local(after, 0x03, 0x08).filter(|_| !self.layout.jumped_to[after])?;
            if again != slot {
                return None;
            }
            next = stored;
        }
        None
    }

    // ---- Reads into registers ----

    /// The kind of number the value that comes on top before `next` is used as.
    fn wanted(&self, next: usize) -> Option<Class> {
        if self.wrong.is_strange(self.pc) {
            return None;
        }
        let neutral = if self.wrong.wants_doubles() { Class::Real } else { Class::Int };
        let code = &self.chunk.code;
        let mut other = self.state.stack.last().map_or(0, |operand| self.kinds(*operand));
        let (mut pc, mut above) = (next, 0);
        for _ in 0..24 {
            if pc >= code.len() || self.layout.jumped_to[pc] || self.is_entry(pc) || (always_stops(self.chunk, pc) && self.inline_at(pc).is_none()) {
                return None;
            }
            let (length, takes, gives) = shape(code, pc)?;
            if takes > above {
                let numeric = other != 0 && other & !NUMERIC == 0;
                let class = if other == DOUBLE { Class::Real } else { neutral };
                return match code[pc] {
                    0x13 => Some(Class::Real),
                    0x10..=0x12 | 0x15 => match self.stored_next(pc + 1) {
                        Some((_, stored)) if code[pc] == 0x10 => Some(stored),
                        _ => (code[pc] != 0x10 || numeric).then_some(class),
                    },
                    0x14 | 0x19..=0x1b => numeric.then_some(class),
                    0x1e | 0x1f | 0x23..=0x27 | 0x69..=0x6b | 0x6d | 0x6e => Some(neutral),
                    0x54 if above == 0 && neutral == Class::Int => Some(neutral),
                    0x04 | 0x09 => self.stored_next(pc).map(|(_, class)| class),
                    _ => None,
                };
            }
            other = match code[pc] {
                op @ (0x01 | 0x0f) => match self.chunk.constants.get(operand(code, pc + 1, if op == 0x01 { 1 } else { 2 })) {
                    Some(ConstEntry::Int(value)) if i32::try_from(*value).is_ok() => INT,
                    Some(ConstEntry::Int(_) | ConstEntry::Float(_)) => DOUBLE,
                    _ => 0,
                },
                op @ (0x03 | 0x08) => {
                    let slot = operand(code, pc + 1, if op == 0x03 { 1 } else { 2 });
                    if self.shared.get(slot) == Some(&false) { self.state.kinds[slot] } else { 0 }
                }
                0x11 | 0x12 | 0x13 | 0x15 => NUMERIC,
                _ => 0,
            };
            above = above - takes + gives;
            pc += length;
        }
        None
    }

    fn number_for(&mut self, class: Class) -> Operand {
        match class {
            Class::Int => Operand::Whole { register: self.int(), bits: 31 },
            Class::Real => Operand::Real(self.double()),
        }
    }

    /// Reads the number at a place into a register, or goes to `otherwise`.
    fn read_number(&mut self, from: (u32, i16), number: Operand, otherwise: Label) {
        let (tag, is) = (self.tag_of(from.0, from.1), self.int());
        match number {
            Operand::Real(register) => {
                let (double, not, whole, done) = (self.emit.label(), self.emit.label(), self.emit.label(), self.emit.label());
                self.emit.compare(IntCmpOp::Eq, is, Int::Reg(tag), Int::Is(tag::NUMBER));
                self.emit.branch(is, double, not);
                self.emit.start(double);
                self.emit.load_double(register, from.0, from.1 + 8);
                self.emit.jump(done);
                self.emit.start(not);
                self.emit.compare(IntCmpOp::Eq, is, Int::Reg(tag), Int::Is(tag::INT));
                self.emit.branch(is, whole, otherwise);
                self.emit.start(whole);
                self.emit.load(I32, is, from.0, from.1 + 4);
                self.emit.int_to_double(register, Int::Reg(is));
                self.emit.jump(done);
                self.emit.start(done);
            }
            Operand::Whole { register, .. } => {
                self.emit.compare(IntCmpOp::Eq, is, Int::Reg(tag), Int::Is(tag::INT));
                self.need(is, otherwise);
                self.emit.load(I32, register, from.0, from.1 + 4);
            }
            _ => {}
        }
    }

    /// Moves what a helper read, on top, into `number`; the interpreter goes on at `next` when it cannot.
    fn read_after(&mut self, next: usize, number: Operand) {
        let depth = self.state.stack.len() - 1;
        let wrong = self.emit.label();
        let is_first = matches!(number, Operand::Whole { .. }) && !self.wrong.wants_doubles();
        let note = if is_first { Note::Int } else { Note::Number(self.pc) };
        self.exits.push(Exit { label: wrong, pc: next, state: self.state.clone(), wrong: Some(note) });
        self.read_number((LOCALS, self.home(depth)), number, wrong);
    }

    // ---- Control ----

    /// Where to go when the interpreter must run this instruction after all.
    fn bail(&mut self) -> Label {
        if let Some(label) = self.way_out {
            return label;
        }
        let label = self.emit.label();
        self.way_out = Some(label);
        label
    }

    /// Goes on only when `condition` holds.
    fn need(&mut self, condition: u32, otherwise: Label) {
        let on = self.emit.label();
        self.emit.branch(condition, on, otherwise);
        self.emit.start(on);
    }

    /// Records the state for a jump to `to`, which is ahead.
    fn arrive(&mut self, to: usize) {
        if self.is_entry(to) {
            return;
        }
        if self.layout.ways[to] == 1 {
            self.waiting.insert(to, self.state.clone());
            return;
        }
        let state = &self.state;
        match self.waiting.get_mut(&to) {
            None => {
                self.waiting.insert(to, self.state.clone());
            }
            Some(known) => {
                for (kinds, more) in known.kinds.iter_mut().zip(&state.kinds) {
                    *kinds |= more;
                }
                for (operand, more) in known.stack.iter_mut().zip(&state.stack) {
                    if let (Operand::Home(kinds), Operand::Home(more)) = (operand, more) {
                        *kinds |= more;
                    }
                }
                for (unsaved, more) in known.unsaved.iter_mut().zip(&state.unsaved) {
                    *unsaved |= more;
                }
                known.this_checked &= state.this_checked;
            }
        }
    }

    /// Whether a jump to `to` may leave operands where they are.
    fn loose(&self, to: usize) -> bool {
        self.layout.ways[to] == 1 && !self.is_entry(to)
    }

    /// Jumps to a block ahead or behind.
    fn go(&mut self, to: usize) {
        if !self.loose(to) {
            self.settle_all();
            self.meet(to, to);
        }
        let label = self.label_at(to);
        if to > self.pc {
            self.arrive(to);
            self.emit.jump(label);
            return;
        }
        let (left, more) = (self.int(), self.int());
        let empty = self.emit.label();
        self.emit.load(I64, left, CONTEXT, FUEL_AT);
        self.emit.int(IntBinOp::Sub, left, Int::Reg(left), Int::Is(1));
        self.emit.store(Int::Reg(left), CONTEXT, FUEL_AT);
        self.emit.compare(IntCmpOp::SGt, more, Int::Reg(left), Int::Is(0));
        self.emit.branch(more, label, empty);
        self.emit.start(empty);
        self.save();
        self.stop(Stop::Fuel, to, self.state.stack.len());
    }

    fn choose(&mut self, condition: u32, yes: usize, no: usize) {
        let (first, second) = (self.emit.label(), self.emit.label());
        self.emit.branch(condition, first, second);
        let state = self.state.clone();
        self.emit.start(first);
        self.go(yes);
        self.state = state;
        self.emit.start(second);
        self.go(no);
    }

    // ---- Numbers ----

    /// The operand as an integer, when it is known to be one.
    fn whole(&mut self, operand: Operand, depth: usize) -> Option<(Int, u32)> {
        match operand {
            Operand::Int(value) => Some((Int::Is(i64::from(value)), 32 - value.unsigned_abs().leading_zeros())),
            Operand::Whole { register, bits } => Some((Int::Reg(register), bits)),
            _ if self.kinds(operand) == INT => {
                let (base, offset) = self.place(operand, depth)?;
                let register = self.int();
                self.emit.load(I32, register, base, offset + 4);
                Some((Int::Reg(register), 31))
            }
            _ => None,
        }
    }

    /// The operand as a double; goes to `otherwise` when it is not a number.
    fn real(&mut self, operand: Operand, depth: usize, otherwise: Label) -> u32 {
        if let Operand::Real(register) = operand {
            return register;
        }
        let value = self.double();
        if let Operand::Double(constant) = operand {
            self.emit.double_constant(value, constant);
            return value;
        }
        if let Some((whole, _)) = self.whole(operand, depth) {
            self.emit.int_to_double(value, whole);
            return value;
        }
        let kinds = self.kinds(operand);
        let Some((base, offset)) = self.place(operand, depth).filter(|_| kinds & NUMERIC != 0) else {
            // Never a number.
            self.emit.jump(otherwise);
            let dead = self.emit.label();
            self.emit.start(dead);
            return value;
        };
        if kinds == DOUBLE {
            self.emit.load_double(value, base, offset + 8);
            return value;
        }
        let (whole, other, done) = (self.emit.label(), self.emit.label(), self.emit.label());
        let (tag, is) = (self.tag_of(base, offset), self.int());
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(tag), Int::Is(tag::INT));
        self.emit.branch(is, whole, other);
        self.emit.start(whole);
        self.emit.load(I32, is, base, offset + 4);
        self.emit.int_to_double(value, Int::Reg(is));
        self.emit.jump(done);
        self.emit.start(other);
        if kinds & !NUMERIC != 0 {
            self.emit.compare(IntCmpOp::Eq, is, Int::Reg(tag), Int::Is(tag::NUMBER));
            self.need(is, otherwise);
        }
        self.emit.load_double(value, base, offset + 8);
        self.emit.jump(done);
        self.emit.start(done);
        value
    }

    /// The operand as an integer; goes to `otherwise` when it is not kept as one.
    fn whole_or(&mut self, operand: Operand, depth: usize, otherwise: Label) -> Int {
        if let Some((value, _)) = self.whole(operand, depth) {
            return value;
        }
        let kinds = self.kinds(operand);
        let register = self.int();
        let Some((base, offset)) = self.place(operand, depth).filter(|_| kinds & INT != 0) else {
            self.emit.jump(otherwise);
            let dead = self.emit.label();
            self.emit.start(dead);
            return Int::Reg(register);
        };
        let (tag, is) = (self.tag_of(base, offset), self.int());
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(tag), Int::Is(tag::INT));
        self.need(is, otherwise);
        self.emit.load(I32, register, base, offset + 4);
        Int::Reg(register)
    }

    /// The operand modulo 2^32 as a signed integer; stops when it is not a number.
    fn low_word(&mut self, operand: Operand, depth: usize) -> Int {
        match operand {
            Operand::Int(value) => return Int::Is(i64::from(value)),
            Operand::Double(value) => return Int::Is(i64::from(Value::Number(value).to_i32())),
            _ => {}
        }
        if let Some((value, bits)) = self.whole(operand, depth) {
            if bits <= 31 {
                return value;
            }
            let register = self.int();
            self.emit.wrap_int(register, value);
            return Int::Reg(register);
        }
        let out = self.bail();
        let register = self.int();
        let done = self.emit.label();
        let kinds = self.kinds(operand);
        if kinds & INT != 0 {
            let other = self.emit.label();
            let whole = self.whole_or(operand, depth, other);
            self.emit.copy(register, whole);
            self.emit.jump(done);
            self.emit.start(other);
        }
        let value = self.real(operand, depth, out);
        self.emit.double_to_int(register, value);
        // The ends of the range stand for everything beyond them.
        let (moved, inside) = (self.int(), self.int());
        self.emit.int(IntBinOp::Add, moved, Int::Reg(register), Int::Is(1 << 62));
        self.emit.compare(IntCmpOp::SGe, inside, Int::Reg(moved), Int::Is(0));
        self.need(inside, out);
        self.emit.wrap_int(register, Int::Reg(register));
        self.emit.jump(done);
        self.emit.start(done);
        Int::Reg(register)
    }

    /// `+ - * / %`
    fn arithmetic(&mut self, op: u8) -> Option<()> {
        let depth = self.state.stack.len() - 2;
        let before = (op == 0x10).then(|| self.state.clone());
        let (b, a) = (self.pop()?, self.pop()?);
        let (kinds_a, kinds_b) = (self.kinds(a), self.kinds(b));
        let whole = matches!(a, Operand::Int(_) | Operand::Whole { .. }) || kinds_a == INT;
        let whole = whole && (matches!(b, Operand::Int(_) | Operand::Whole { .. }) || kinds_b == INT);
        let positive = |operand: Operand| matches!(operand, Operand::Int(value) if value > 0);
        if whole && op != 0x13 {
            let ((left, bits_a), (right, bits_b)) = (self.whole(a, depth)?, self.whole(b, depth + 1)?);
            let register = self.int();
            match op {
                0x10 | 0x11 if bits_a.max(bits_b) < EXACT_BITS => {
                    self.emit.int(if op == 0x10 { IntBinOp::Add } else { IntBinOp::Sub }, register, left, right);
                    self.push(Operand::Whole { register, bits: bits_a.max(bits_b) + 1 });
                    return Some(());
                }
                0x12 if bits_a + bits_b <= EXACT_BITS => {
                    self.emit.int(IntBinOp::Mul, register, left, right);
                    if !positive(a) && !positive(b) {
                        // A zero product of a negative factor is -0.
                        let out = self.bail();
                        let (zero, sign, check, on) = (self.int(), self.int(), self.emit.label(), self.emit.label());
                        self.emit.compare(IntCmpOp::Eq, zero, Int::Reg(register), Int::Is(0));
                        self.emit.branch(zero, check, on);
                        self.emit.start(check);
                        self.emit.int(IntBinOp::Or, sign, left, right);
                        self.emit.compare(IntCmpOp::SGe, sign, Int::Reg(sign), Int::Is(0));
                        self.emit.branch(sign, on, out);
                        self.emit.start(on);
                    }
                    self.push(Operand::Whole { register, bits: bits_a + bits_b });
                    return Some(());
                }
                0x15 if positive(b) => {
                    let out = self.bail();
                    self.emit.compare(IntCmpOp::SGe, register, left, Int::Is(0));
                    self.need(register, out);
                    self.emit.int(IntBinOp::SRem, register, left, right);
                    self.push(Operand::Whole { register, bits: bits_b.min(31) });
                    return Some(());
                }
                _ => {}
            }
        }
        let numeric = (kinds_a | kinds_b) & !NUMERIC == 0;
        let real = op == 0x13 || kinds_a == DOUBLE || kinds_b == DOUBLE;
        if real && op != 0x15 && (op != 0x10 || numeric) {
            let out = self.bail();
            let (left, right) = (self.real(a, depth, out), self.real(b, depth + 1, out));
            let register = self.double();
            self.emit.double(double_op(op), register, left, right);
            self.push(Operand::Real(register));
            return Some(());
        }
        if let Some(state) = before.filter(|_| !numeric)
            && let Some((slot, class)) = self.stored_next(self.pc + 1)
        {
            let wrong = self.emit.label();
            self.exits.push(Exit { label: wrong, pc: self.pc, state, wrong: Some(Note::Local(slot)) });
            if class == Class::Int {
                let (left, right) = (self.whole_or(a, depth, wrong), self.whole_or(b, depth + 1, wrong));
                let register = self.int();
                self.emit.int(IntBinOp::Add, register, left, right);
                self.push(Operand::Whole { register, bits: 32 });
            } else {
                let (left, right) = (self.real(a, depth, wrong), self.real(b, depth + 1, wrong));
                let register = self.double();
                self.emit.double(FloatBinOp::FAdd, register, left, right);
                self.push(Operand::Real(register));
            }
            return Some(());
        }
        // Integers, then doubles, then whatever the helper knows.
        let home = self.home(depth);
        let (doubles, slow, done) = (self.emit.label(), self.emit.label(), self.emit.label());
        let long = |operand: Operand| matches!(operand, Operand::Whole { bits: 32.., .. });
        if kinds_a & INT != 0 && kinds_b & INT != 0 && !(op == 0x12 && (long(a) || long(b))) {
            let (left, right) = (self.whole_or(a, depth, doubles), self.whole_or(b, depth + 1, doubles));
            let (register, check) = (self.int(), self.int());
            match op {
                0x10 => self.emit.int(IntBinOp::Add, register, left, right),
                0x11 => self.emit.int(IntBinOp::Sub, register, left, right),
                0x12 => {
                    self.emit.int(IntBinOp::Mul, register, left, right);
                    self.emit.compare(IntCmpOp::Ne, check, Int::Reg(register), Int::Is(0));
                    self.need(check, doubles);
                }
                _ => {
                    self.emit.compare(IntCmpOp::SGt, check, right, Int::Is(0));
                    self.need(check, doubles);
                    self.emit.compare(IntCmpOp::SGe, check, left, Int::Is(0));
                    self.need(check, doubles);
                    self.emit.int(IntBinOp::SRem, register, left, right);
                }
            }
            let low = self.int();
            self.emit.wrap_int(low, Int::Reg(register));
            self.emit.compare(IntCmpOp::Eq, check, Int::Reg(low), Int::Reg(register));
            self.need(check, doubles);
            self.store_int(Int::Reg(register), LOCALS, home);
            self.emit.jump(done);
        } else {
            self.emit.jump(doubles);
        }
        self.emit.start(doubles);
        if op != 0x15 {
            let (left, right) = (self.real(a, depth, slow), self.real(b, depth + 1, slow));
            let register = self.double();
            self.emit.double(double_op(op), register, left, right);
            self.store_double(register, LOCALS, home);
            self.emit.jump(done);
        } else {
            self.emit.jump(slow);
        }
        self.emit.start(slow);
        if op == 0x15 || !numeric {
            let out = self.bail();
            let (left, right) = (self.pointer(a, depth), self.pointer(b, depth + 1));
            let (to, ok) = (self.address(LOCALS, home), self.int());
            let owned = owned(a, kinds_a, helpers::OWNS_FIRST) | owned(b, kinds_b, helpers::OWNS_SECOND);
            self.emit.call(helpers::arithmetic as *const () as usize, &[Int::Is(i64::from(op)), left, right, Int::Is(owned), to], ok);
            self.need(ok, out);
        }
        self.emit.jump(done);
        self.emit.start(done);
        self.push(Operand::Home(if op == 0x10 && !numeric { NUMERIC | STRING } else { NUMERIC }));
        Some(())
    }

    fn bits(&mut self, op: u8) -> Option<()> {
        let depth = self.state.stack.len() - 2;
        let (b, a) = (self.pop()?, self.pop()?);
        let left = self.low_word(a, depth);
        let right = self.low_word(b, depth + 1);
        let register = self.int();
        let mut bits = 31;
        match op {
            0x24 => {
                self.emit.int(IntBinOp::And, register, left, right);
                for side in [left, right] {
                    if let Int::Is(mask @ 0..) = side {
                        bits = bits.min(64 - mask.leading_zeros());
                    }
                }
            }
            0x25 => self.emit.int(IntBinOp::Or, register, left, right),
            0x26 => self.emit.int(IntBinOp::Xor, register, left, right),
            _ => {
                let count = match right {
                    Int::Is(count) => Int::Is(count & 31),
                    count => {
                        let masked = self.int();
                        self.emit.int(IntBinOp::And, masked, count, Int::Is(31));
                        Int::Reg(masked)
                    }
                };
                match op {
                    0x1e => {
                        self.emit.int(IntBinOp::Shl, register, left, count);
                        self.emit.wrap_int(register, Int::Reg(register));
                    }
                    0x1f => self.emit.int(IntBinOp::AShr, register, left, count),
                    _ => {
                        self.emit.int(IntBinOp::And, register, left, Int::Is(0xffff_ffff));
                        self.emit.int(IntBinOp::LShr, register, Int::Reg(register), count);
                        bits = 32;
                    }
                }
            }
        }
        self.push(Operand::Whole { register, bits });
        Some(())
    }

    /// `ToNumeric`, unary plus, minus, `++` and `--`.
    fn unary(&mut self, op: u8) -> Option<()> {
        let depth = self.state.stack.len() - 1;
        let a = self.pop()?;
        let kinds = self.kinds(a);
        let out = self.bail();
        if kinds & !NUMERIC != 0 {
            let Some((base, offset)) = self.place(a, depth) else {
                self.emit.jump(out);
                let dead = self.emit.label();
                self.emit.start(dead);
                self.push(Operand::Int(0));
                return Some(());
            };
            let (tag, is) = (self.tag_of(base, offset), self.int());
            self.emit.int(IntBinOp::Sub, tag, Int::Reg(tag), Int::Is(tag::INT));
            self.emit.compare(IntCmpOp::ULt, is, Int::Reg(tag), Int::Is(2));
            self.need(is, out);
        }
        let numeric = kinds & NUMERIC;
        if let Operand::Local(slot) = a {
            self.state.kinds[slot] = numeric;
        }
        let a = if let Operand::Home(_) = a { Operand::Home(numeric) } else { a };
        self.push(a);
        match op {
            0x69 | 0x6e => {}
            0x6a | 0x6b => {
                self.push(Operand::Int(1));
                self.arithmetic(if op == 0x6a { 0x10 } else { 0x11 })?;
            }
            _ => {
                self.pop()?;
                if let Some((value, bits)) = self.whole(a, depth) {
                    let register = self.int();
                    self.emit.compare(IntCmpOp::Ne, register, value, Int::Is(0));
                    self.need(register, out);
                    self.emit.int(IntBinOp::Sub, register, Int::Is(0), value);
                    // The smallest integer has no positive twin of its size.
                    self.push(Operand::Whole { register, bits: bits + 1 });
                } else {
                    let value = self.real(a, depth, out);
                    let register = self.double();
                    self.emit.negate_double(register, value);
                    self.push(Operand::Real(register));
                }
            }
        }
        Some(())
    }

    // ---- Truth ----

    fn comparison(&mut self, op: u8) -> Option<()> {
        let depth = self.state.stack.len() - 2;
        let (b, a) = (self.pop()?, self.pop()?);
        let (kinds_a, kinds_b) = (self.kinds(a), self.kinds(b));
        let result = self.int();
        let equality = matches!(op, 0x17 | 0x1c | 0x2a | 0x2b);
        let negated = matches!(op, 0x1c | 0x2b);
        let settled = |operand: Operand| matches!(operand, Operand::Undefined | Operand::Null) || (matches!(operand, Operand::Bool(_)) && op < 0x20);
        if equality && (settled(a) || settled(b)) {
            // Against undefined, null or a boolean only the tag and a byte matter.
            let ((constant, _), (other, at)) = if settled(b) { ((b, depth), (a, depth)) } else { ((a, depth), (b, depth + 1)) };
            let is = if negated { IntCmpOp::Ne } else { IntCmpOp::Eq };
            let word = match constant {
                Operand::Undefined => tag::UNDEFINED,
                Operand::Null => tag::NULL,
                Operand::Bool(value) => tag::BOOL | i64::from(value) << 8,
                _ => 0,
            };
            match self.place(other, at) {
                None => {
                    // A constant or a register: its kind says it all but for a flag's value.
                    let equal = match (constant, other) {
                        (Operand::Bool(value), Operand::Flag(register)) => {
                            self.emit.compare(is, result, Int::Reg(register), Int::Is(i64::from(value)));
                            self.push(Operand::Flag(result));
                            return Some(());
                        }
                        (Operand::Undefined | Operand::Null, Operand::Undefined | Operand::Null) => op >= 0x20 || constant == other,
                        _ => constant == other,
                    };
                    self.push(Operand::Bool(equal != negated));
                }
                Some((base, offset)) => {
                    let tag = self.tag_of(base, offset);
                    match constant {
                        _ if op >= 0x20 => self.emit.compare(if negated { IntCmpOp::SGt } else { IntCmpOp::SLe }, result, Int::Reg(tag), Int::Is(tag::NULL)),
                        Operand::Bool(_) => {
                            // Only a boolean has its value in the second byte.
                            let (boolean, done) = (self.emit.label(), self.emit.label());
                            let same = self.int();
                            self.emit.copy(result, Int::Is(i64::from(negated)));
                            self.emit.compare(IntCmpOp::Eq, same, Int::Reg(tag), Int::Is(tag::BOOL));
                            self.emit.branch(same, boolean, done);
                            self.emit.start(boolean);
                            self.emit.load(I8, same, base, offset + 1);
                            self.emit.compare(is, result, Int::Reg(same), Int::Is(word >> 8));
                            self.emit.jump(done);
                            self.emit.start(done);
                        }
                        _ => self.emit.compare(is, result, Int::Reg(tag), Int::Is(word)),
                    }
                    self.forget(other, at);
                    self.push(Operand::Flag(result));
                }
            }
            return Some(());
        }
        let (whole, real) = match op {
            0x14 => (IntCmpOp::SLt, FloatCmpOp::Lt),
            0x19 => (IntCmpOp::SLe, FloatCmpOp::Le),
            0x1a => (IntCmpOp::SGt, FloatCmpOp::Gt),
            0x1b => (IntCmpOp::SGe, FloatCmpOp::Ge),
            _ if negated => (IntCmpOp::Ne, FloatCmpOp::Ne),
            _ => (IntCmpOp::Eq, FloatCmpOp::Eq),
        };
        let is_whole = |operand: Operand, kinds: Kinds| matches!(operand, Operand::Int(_) | Operand::Whole { .. }) || kinds == INT;
        if is_whole(a, kinds_a) && is_whole(b, kinds_b) {
            let ((left, _), (right, _)) = (self.whole(a, depth)?, self.whole(b, depth + 1)?);
            self.emit.compare(whole, result, left, right);
            self.push(Operand::Flag(result));
            return Some(());
        }
        let numeric = (kinds_a | kinds_b) & !NUMERIC == 0;
        let (doubles, slow, done) = (self.emit.label(), self.emit.label(), self.emit.label());
        if kinds_a & INT != 0 && kinds_b & INT != 0 {
            let (left, right) = (self.whole_or(a, depth, doubles), self.whole_or(b, depth + 1, doubles));
            self.emit.compare(whole, result, left, right);
            self.emit.jump(done);
        } else {
            self.emit.jump(doubles);
        }
        self.emit.start(doubles);
        if numeric || (!equality && kinds_a & NUMERIC != 0 && kinds_b & NUMERIC != 0) {
            let (left, right) = (self.real(a, depth, slow), self.real(b, depth + 1, slow));
            self.emit.compare_double(real, result, left, right);
            self.emit.jump(done);
        } else {
            self.emit.jump(slow);
        }
        self.emit.start(slow);
        if !numeric {
            let (left, right) = (self.pointer(a, depth), self.pointer(b, depth + 1));
            let owned = owned(a, kinds_a, helpers::OWNS_FIRST) | owned(b, kinds_b, helpers::OWNS_SECOND);
            self.emit.call(helpers::compare as *const () as usize, &[Int::Is(i64::from(op)), left, right, Int::Is(owned)], result);
            if !matches!(op, 0x17 | 0x1c) {
                let out = self.bail();
                let known = self.int();
                self.emit.compare(IntCmpOp::Ne, known, Int::Reg(result), Int::Is(2));
                self.need(known, out);
            }
        }
        self.emit.jump(done);
        self.emit.start(done);
        self.push(Operand::Flag(result));
        Some(())
    }

    /// Whether an operand counts as true, as 0 or 1; the operand is let go of.
    fn truth(&mut self, operand: Operand, depth: usize) -> Int {
        let constant = |value: bool| Int::Is(i64::from(value));
        match operand {
            Operand::Flag(register) => return Int::Reg(register),
            Operand::Undefined | Operand::Null => return constant(false),
            Operand::Bool(value) => return constant(value),
            Operand::Int(value) => return constant(value != 0),
            Operand::Double(value) => return constant(value != 0.0 && !value.is_nan()),
            Operand::This => return constant(true),
            Operand::Text(index) => return constant(crate::runtime::builtins::is_truthy(&self.constants[index])),
            _ => {}
        }
        let result = self.int();
        if let Operand::Whole { register, .. } = operand {
            self.emit.compare(IntCmpOp::Ne, result, Int::Reg(register), Int::Is(0));
            return Int::Reg(result);
        }
        if let Operand::Real(register) = operand {
            let (zero, number) = (self.double(), self.int());
            self.emit.double_constant(zero, 0.0);
            self.emit.compare_double(FloatCmpOp::Ne, result, register, zero);
            self.emit.compare_double(FloatCmpOp::Eq, number, register, register);
            self.emit.int(IntBinOp::And, result, Int::Reg(result), Int::Reg(number));
            return Int::Reg(result);
        }
        let kinds = self.kinds(operand);
        let Some((base, offset)) = self.place(operand, depth) else { return Int::Is(0) };
        if kinds == BOOL {
            self.emit.load(I8, result, base, offset + 1);
            return Int::Reg(result);
        }
        let done = self.emit.label();
        let (tag, is) = (self.tag_of(base, offset), self.int());
        let (boolean, not) = (self.emit.label(), self.emit.label());
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(tag), Int::Is(tag::BOOL));
        self.emit.branch(is, boolean, not);
        self.emit.start(boolean);
        self.emit.load(I8, result, base, offset + 1);
        self.emit.jump(done);
        self.emit.start(not);
        let (nothing, something) = (self.emit.label(), self.emit.label());
        self.emit.copy(result, Int::Is(0));
        self.emit.compare(IntCmpOp::SLe, is, Int::Reg(tag), Int::Is(tag::NULL));
        self.emit.branch(is, done, something);
        self.emit.start(something);
        self.emit.copy(result, Int::Is(1));
        self.emit.int(IntBinOp::Sub, tag, Int::Reg(tag), Int::Is(tag::OBJECT));
        self.emit.compare(IntCmpOp::ULt, is, Int::Reg(tag), Int::Is(tag::CELL - tag::OBJECT));
        self.emit.branch(is, done, nothing);
        self.emit.start(nothing);
        let value = self.address(base, offset);
        self.emit.call(helpers::truthy as *const () as usize, &[value], result);
        self.forget(operand, depth);
        self.emit.jump(done);
        self.emit.start(done);
        Int::Reg(result)
    }

    // ---- Locals ----

    /// The address of a local that may live in a capture cell.
    fn shared_local(&mut self, slot: usize) -> u32 {
        let (cell, done) = (self.emit.label(), self.emit.label());
        let (address, is) = (self.int(), self.int());
        self.emit.int(IntBinOp::Add, address, Int::Reg(LOCALS), Int::Is(i64::from(local_at(slot))));
        let tag = self.tag_of(LOCALS, local_at(slot));
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(tag), Int::Is(tag::CELL));
        self.emit.branch(is, cell, done);
        self.emit.start(cell);
        self.emit.load(I64, address, LOCALS, local_at(slot) + 8);
        self.emit.int(IntBinOp::Mul, address, Int::Reg(address), Int::Is(SIZE as i64));
        self.emit.int(IntBinOp::Add, address, Int::Reg(address), Int::Reg(CELLS));
        self.emit.jump(done);
        self.emit.start(done);
        address
    }

    fn load_local(&mut self, slot: usize) -> Option<()> {
        if slot >= self.locals {
            return None;
        }
        if self.shared[slot] {
            let from = self.shared_local(slot);
            let home = self.home(self.state.stack.len());
            self.copy_value((from, 0), (LOCALS, home), ANY);
            self.push(Operand::Home(ANY));
        } else {
            self.push(self.state.known[slot].unwrap_or(Operand::Local(slot)));
        }
        Some(())
    }

    fn store_local(&mut self, slot: usize) -> Option<()> {
        if slot >= self.locals {
            return None;
        }
        let value = self.pop()?;
        let depth = self.state.stack.len();
        if value == Operand::Local(slot) {
            return Some(());
        }
        // Operands still to be read from the local are read now.
        for at in 0..depth {
            if self.state.stack[at] == Operand::Local(slot) {
                self.settle_at(at);
            }
        }
        let kinds = self.kinds(value);
        let to = if self.shared[slot] {
            self.settle(value, depth);
            let to = self.shared_local(slot);
            self.drop_value(to, 0, ANY);
            self.copy_bytes((LOCALS, self.home(depth)), (to, 0));
            return Some(());
        } else {
            (LOCALS, local_at(slot))
        };
        match value {
            Operand::Home(_) => {
                self.drop_value(to.0, to.1, self.state.kinds[slot]);
                self.copy_bytes((LOCALS, self.home(depth)), to);
                self.state.known[slot] = None;
            }
            Operand::Local(_) | Operand::This => {
                let from = self.place(value, depth)?;
                self.drop_value(to.0, to.1, self.state.kinds[slot]);
                self.copy_value(from, to, kinds);
                self.state.known[slot] = None;
            }
            _ if self.state.kinds[slot] & COUNTED == 0 && !matches!(value, Operand::Text(_)) && self.loops.is_inside(self.pc) => {
                self.state.known[slot] = Some(value);
                self.state.unsaved[slot] = true;
                self.state.kinds[slot] = kinds;
                return Some(());
            }
            _ => {
                self.drop_value(to.0, to.1, self.state.kinds[slot]);
                self.store(value, to.0, to.1);
                self.state.known[slot] = Some(value);
            }
        }
        self.state.unsaved[slot] = false;
        self.state.kinds[slot] = kinds;
        Some(())
    }

    // ---- Properties ----

    fn name(&self, index: usize) -> Option<Int> {
        match self.chunk.constants.get(index)? {
            ConstEntry::String(name) => Some(Int::Is(name as *const JsStr as i64)),
            _ => None,
        }
    }

    /// The place for an instruction's result, which becomes the top operand.
    fn result(&mut self) -> Int {
        let home = self.home(self.state.stack.len());
        self.push(Operand::Home(ANY));
        self.address(LOCALS, home)
    }

    fn get_property(&mut self, name: Int, next: usize) -> Option<()> {
        let depth = self.state.stack.len() - 1;
        let out = self.bail();
        let object = self.pop()?;
        let kinds = self.kinds(object);
        let from = self.pointer(object, depth);
        if let Int::Is(address) = name
            // SAFETY: a constant of the chunk.
            && unsafe { &**(address as *const JsStr) } == "length"
            && let Int::Reg(from) = from
        {
            return self.get_length(from, name, owned(object, kinds, helpers::OWNS_FIRST), out, next);
        }
        let number = self.wanted(next).map(|class| self.number_for(class));
        let site = super::one_more(&mut self.sites.reads);
        let (to, ok) = (self.result(), self.int());
        let inline = match (from, to) {
            (Int::Reg(from), Int::Reg(to)) if kinds & (1 << tag::OBJECT | 1 << tag::MAP | 1 << tag::SET | STRING) != 0 => Some((from, to)),
            _ => None,
        };
        let (slow, done) = (self.emit.label(), self.emit.label());
        if let Some((from, to)) = inline {
            // After a `Dup` it may be the method of a call, which the prototype has.
            let method = self.after_dup;
            let (other, strange) = if method { (self.emit.label(), self.emit.label()) } else { (slow, slow) };
            let at = self.own_property(from, site, other, strange, slow);
            match number {
                Some(number) => self.read_number((at, 0), number, slow),
                None => self.copy_value((at, 0), (to, 0), ANY),
            }
            self.emit.jump(done);
            if method {
                self.emit.start(other);
                self.inherited_property(from, site, to, slow);
                self.emit.jump(done);
                self.emit.start(strange);
                let at = self.home_property(from, site, slow);
                if owned(object, kinds, 1) != 0 {
                    self.drop_value(from, 0, kinds);
                }
                self.copy_value((at, 0), (to, 0), ANY);
                self.emit.jump(done);
            }
            self.emit.start(slow);
        }
        self.emit.call(
            helpers::get_property as *const () as usize,
            &[Int::Reg(CONTEXT), from, name, Int::Is(owned(object, kinds, helpers::OWNS_FIRST)), to, Int::Is(site)],
            ok,
        );
        self.need(ok, out);
        if let Some(number) = number {
            self.read_after(next, number);
        }
        if inline.is_some() {
            self.emit.jump(done);
            self.emit.start(done);
        }
        self.replace_top(number);
        Some(())
    }

    fn replace_top(&mut self, number: Option<Operand>) {
        if let (Some(number), Some(top)) = (number, self.state.stack.last_mut()) {
            *top = number;
        }
    }

    /// Copies the property the prototype has as `site` remembers. Goes to `slow` for another kind
    /// of object. The value at `from` is an object with shared keys.
    fn inherited_property(&mut self, from: u32, site: i64, to: u32, slow: Label) {
        const ABOVE: usize = std::mem::offset_of!(Site, above);
        let at = |field: usize| (ABOVE + field) as i16;
        let layout = object_layout();
        let (known, objects, object) = (self.int(), self.int(), self.int());
        self.emit.copy(known, Int::Is(site));
        self.emit.load(I64, objects, CONTEXT, OBJECTS_AT);
        self.emit.load(I64, objects, objects, 0);
        self.emit.load(I64, object, from, 8);
        self.emit.int(IntBinOp::Mul, object, Int::Reg(object), Int::Is(layout.size as i64));
        self.emit.int(IntBinOp::Add, object, Int::Reg(object), Int::Reg(objects));
        let (one, two, is) = (self.int(), self.int(), self.int());
        self.emit.load(I64, one, object, layout.table as i16);
        self.emit.load(I64, one, one, layout.table_id as i16);
        self.emit.load(I64, two, known, at(std::mem::offset_of!(Inherited, keys)));
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(one), Int::Reg(two));
        self.need(is, slow);
        self.emit.load(I64, one, object, layout.count as i16);
        self.emit.load(I64, two, known, at(std::mem::offset_of!(Inherited, count)));
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(one), Int::Reg(two));
        self.need(is, slow);
        // The word the four bytes of the prototype are in, all of it the object's.
        self.emit.load(I64, one, object, (layout.prototype & !7) as i16);
        self.emit.int(IntBinOp::Shl, one, Int::Reg(one), Int::Is(32 - 8 * (layout.prototype as i64 & 7)));
        self.emit.int(IntBinOp::LShr, one, Int::Reg(one), Int::Is(32));
        self.emit.load(I64, two, known, at(std::mem::offset_of!(Inherited, prototype)));
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(one), Int::Reg(two));
        self.need(is, slow);
        self.emit.load(I64, two, known, at(std::mem::offset_of!(Inherited, epoch)));
        self.heap_field(std::mem::offset_of!(crate::runtime::Heap, chain_epoch), Int::Reg(two), slow);
        self.emit.load(I64, one, known, at(std::mem::offset_of!(Inherited, holder)));
        self.emit.int(IntBinOp::Add, one, Int::Reg(one), Int::Reg(objects));
        self.emit.load(I64, one, one, layout.values as i16);
        self.emit.load(I64, two, known, at(std::mem::offset_of!(Inherited, at)));
        self.emit.int(IntBinOp::Add, one, Int::Reg(one), Int::Reg(two));
        self.copy_value((one, 0), (to, 0), ANY);
    }

    /// The place of the property that `site` remembers. Goes to `other` for another kind of object,
    /// and to `slow` for one without shared keys.
    fn own_property(&mut self, from: u32, site: i64, other: Label, strange: Label, slow: Label) -> u32 {
        let layout = object_layout();
        let is = self.int();
        let tag = self.tag_of(from, 0);
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(tag), Int::Is(tag::OBJECT));
        self.need(is, strange);
        let (object, objects) = (self.int(), self.int());
        self.emit.load(I64, object, from, 8);
        self.emit.int(IntBinOp::Mul, object, Int::Reg(object), Int::Is(layout.size as i64));
        self.emit.load(I64, objects, CONTEXT, OBJECTS_AT);
        self.emit.load(I64, objects, objects, 0);
        self.emit.int(IntBinOp::Add, object, Int::Reg(object), Int::Reg(objects));
        let word = objects;
        self.emit.load(I64, word, object, layout.keys as i16);
        self.emit.compare(IntCmpOp::Ne, is, Int::Reg(word), Int::Is(NO_KEYS as i64));
        self.need(is, slow);
        let (known, at) = (self.int(), self.int());
        self.emit.copy(known, Int::Is(site));
        self.emit.load(I64, word, object, layout.table as i16);
        self.emit.load(I64, word, word, layout.table_id as i16);
        self.emit.load(I64, at, known, std::mem::offset_of!(Site, keys) as i16);
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(word), Int::Reg(at));
        self.need(is, other);
        self.emit.load(I64, at, known, std::mem::offset_of!(Site, at) as i16);
        self.emit.load(I64, word, object, layout.count as i16);
        self.emit.int(IntBinOp::Mul, word, Int::Reg(word), Int::Is(SIZE as i64));
        self.emit.compare(IntCmpOp::ULt, is, Int::Reg(at), Int::Reg(word));
        self.need(is, other);
        self.emit.load(I64, word, object, layout.values as i16);
        self.emit.int(IntBinOp::Add, at, Int::Reg(at), Int::Reg(word));
        at
    }

    /// The place of the property that `site` remembers in the prototype of values of this kind,
    /// which are no objects.
    fn home_property(&mut self, from: u32, site: i64, slow: Label) -> u32 {
        use crate::runtime::Heap;
        let (known, word, is) = (self.int(), self.int(), self.int());
        let tag = self.tag_of(from, 0);
        self.emit.copy(known, Int::Is(site));
        self.emit.load(I64, word, known, std::mem::offset_of!(Site, kind) as i16);
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(tag), Int::Reg(word));
        self.need(is, slow);
        self.emit.load(I64, word, known, std::mem::offset_of!(Site, epoch) as i16);
        self.heap_field(std::mem::offset_of!(Heap, chain_epoch), Int::Reg(word), slow);
        self.heap_field(std::mem::offset_of!(Heap, odd_receivers), Int::Is(0), slow);
        let (found, tables) = (self.emit.label(), table_layout());
        for (kind, at) in [(tag::MAP, tables.maps), (tag::SET, tables.sets)] {
            let (table, other) = (self.emit.label(), self.emit.label());
            self.emit.compare(IntCmpOp::Eq, is, Int::Reg(tag), Int::Is(kind));
            self.emit.branch(is, table, other);
            self.emit.start(table);
            let base = self.int();
            self.emit.load(I64, base, CONTEXT, HEAP_AT);
            self.emit.int(IntBinOp::Add, base, Int::Reg(base), Int::Is(at as i64));
            self.emit.load(I64, base, base, 0);
            self.emit.load(I64, word, from, 8);
            self.emit.int(IntBinOp::Mul, word, Int::Reg(word), Int::Is(tables.size as i64));
            self.emit.int(IntBinOp::Add, word, Int::Reg(word), Int::Reg(base));
            self.emit.load(I8, word, word, tables.weak as i16);
            self.emit.int(IntBinOp::And, word, Int::Reg(word), Int::Is(1));
            self.emit.compare(IntCmpOp::Eq, is, Int::Reg(word), Int::Is(0));
            self.emit.branch(is, found, slow);
            self.emit.start(other);
        }
        self.emit.jump(found);
        self.emit.start(found);
        let layout = object_layout();
        let (object, at) = (self.int(), self.int());
        self.emit.load(I64, word, CONTEXT, OBJECTS_AT);
        self.emit.load(I64, word, word, 0);
        self.emit.load(I64, object, known, std::mem::offset_of!(Site, home) as i16);
        self.emit.int(IntBinOp::Add, object, Int::Reg(object), Int::Reg(word));
        self.emit.load(I64, word, object, layout.table as i16);
        self.emit.load(I64, word, word, layout.table_id as i16);
        self.emit.load(I64, at, known, std::mem::offset_of!(Site, keys) as i16);
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(word), Int::Reg(at));
        self.need(is, slow);
        self.emit.load(I64, at, known, std::mem::offset_of!(Site, at) as i16);
        self.emit.load(I64, word, object, layout.values as i16);
        self.emit.int(IntBinOp::Add, at, Int::Reg(at), Int::Reg(word));
        let tag = self.tag_of(at, 0);
        self.emit.compare(IntCmpOp::Ne, is, Int::Reg(tag), Int::Is(tag::UNDEFINED));
        self.need(is, slow);
        at
    }

    /// Writes an uncounted value over another in a property that `site` remembers. Ends the block.
    fn write_property(&mut self, object: u32, value: Operand, depth: usize, site: i64, slow: Label, done: Label) {
        let kinds = self.kinds(value);
        if kinds & !COUNTED == 0 {
            return self.emit.jump(slow);
        }
        let is = self.int();
        if let Some(from) = self.place(value, depth).filter(|_| kinds & COUNTED != 0) {
            let tag = self.tag_of(from.0, from.1);
            self.emit.compare(IntCmpOp::SLt, is, Int::Reg(tag), Int::Is(tag::STRING));
            self.need(is, slow);
        }
        let at = self.own_property(object, site, slow, slow, slow);
        let tag = self.tag_of(at, 0);
        self.emit.compare(IntCmpOp::SLt, is, Int::Reg(tag), Int::Is(tag::STRING));
        self.need(is, slow);
        match self.place(value, depth) {
            Some(from) => self.copy_bytes(from, (at, 0)),
            None => self.store(value, at, 0),
        }
        let (epoch, count) = (self.int(), self.int());
        self.emit.copy(epoch, Int::Is(site));
        self.emit.load(I64, epoch, epoch, std::mem::offset_of!(WriteSite, written) as i16);
        self.emit.load(I64, count, epoch, 0);
        self.emit.int(IntBinOp::Add, count, Int::Reg(count), Int::Is(1));
        self.emit.store(Int::Reg(count), epoch, 0);
        self.emit.jump(done);
    }

    /// Whether heap field `at` is what register `with` or a number says; goes to `otherwise` when not.
    fn heap_field(&mut self, at: usize, with: Int, otherwise: Label) {
        let (field, is) = (self.int(), self.int());
        self.emit.load(I64, field, CONTEXT, HEAP_AT);
        self.emit.int(IntBinOp::Add, field, Int::Reg(field), Int::Is(at as i64));
        self.emit.load(I64, field, field, 0);
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(field), with);
        self.need(is, otherwise);
    }

    /// The place of the vector of the array at `(base, offset)`.
    fn list(&mut self, base: u32, offset: i16) -> u32 {
        let (list, arrays) = (self.int(), self.int());
        self.emit.load(I64, list, base, offset + 8);
        self.emit.int(IntBinOp::Mul, list, Int::Reg(list), Int::Is(list_layout().size as i64));
        self.emit.load(I64, arrays, CONTEXT, ARRAYS_AT);
        self.emit.load(I64, arrays, arrays, 0);
        self.emit.int(IntBinOp::Add, list, Int::Reg(list), Int::Reg(arrays));
        list
    }

    /// The remembered typed array's site, when the object at `(base, offset)` is that array.
    fn known_view(&mut self, base: u32, offset: i16, site: i64, otherwise: Label) -> u32 {
        let (known, seen, id, is) = (self.int(), self.int(), self.int(), self.int());
        self.emit.copy(known, Int::Is(site));
        self.emit.load(I64, seen, known, std::mem::offset_of!(ElementSite, id) as i16);
        self.emit.load(I64, id, base, offset + 8);
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(id), Int::Reg(seen));
        self.need(is, otherwise);
        self.emit.load(I64, seen, known, std::mem::offset_of!(ElementSite, views) as i16);
        self.heap_field(std::mem::offset_of!(crate::runtime::Heap, view_epoch), Int::Reg(seen), otherwise);
        known
    }

    fn get_length(&mut self, from: u32, name: Int, owned: i64, out: Label, next: usize) -> Option<()> {
        let number = self.wanted(next).map(|_| Operand::Whole { register: self.int(), bits: 31 });
        let site = super::one_more(&mut self.sites.elements);
        let to = self.result();
        let Int::Reg(place) = to else { return None };
        let (list, other, view, slow, done) = (self.emit.label(), self.emit.label(), self.emit.label(), self.emit.label(), self.emit.label());
        let (tag, is, length) = (self.tag_of(from, 0), self.int(), self.int());
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(tag), Int::Is(tag::ARRAY));
        self.emit.branch(is, list, other);
        self.emit.start(list);
        // One of them may be longer than its elements.
        self.heap_field(std::mem::offset_of!(crate::runtime::Heap, arrays_restricted), Int::Is(0), slow);
        let vector = self.list(from, 0);
        self.emit.load(I64, length, vector, list_layout().count as i16);
        self.keep_int(length, number, place);
        self.emit.jump(done);
        self.emit.start(other);
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(tag), Int::Is(tag::OBJECT));
        self.emit.branch(is, view, slow);
        self.emit.start(view);
        let known = self.known_view(from, 0, site, slow);
        self.emit.load(I64, length, known, std::mem::offset_of!(ElementSite, chain) as i16);
        self.heap_field(std::mem::offset_of!(crate::runtime::Heap, chain_epoch), Int::Reg(length), slow);
        self.emit.load(I64, length, known, std::mem::offset_of!(ElementSite, length) as i16);
        self.emit.compare(IntCmpOp::ULt, is, Int::Reg(length), Int::Is(1 << 31));
        self.need(is, slow);
        self.keep_int(length, number, place);
        self.emit.jump(done);
        self.emit.start(slow);
        self.emit.call(helpers::get_length as *const () as usize, &[Int::Reg(CONTEXT), Int::Reg(from), name, Int::Is(owned), to, Int::Is(site)], is);
        self.need(is, out);
        if let Some(number) = number {
            self.read_after(next, number);
        }
        self.emit.jump(done);
        self.emit.start(done);
        self.replace_top(number);
        Some(())
    }

    fn keep_int(&mut self, value: u32, number: Option<Operand>, place: u32) {
        match number {
            Some(Operand::Whole { register, .. }) => self.emit.copy(register, Int::Reg(value)),
            _ => self.store_int(Int::Reg(value), place, 0),
        }
    }

    /// Goes to `list` or `view` by what the object is, or to `slow`. Ends the block.
    fn by_kind_of_list(&mut self, object: (u32, i16), list: Label, view: Label, slow: Label) {
        let other = self.emit.label();
        let (tag, is) = (self.tag_of(object.0, object.1), self.int());
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(tag), Int::Is(tag::ARRAY));
        self.emit.branch(is, list, other);
        self.emit.start(other);
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(tag), Int::Is(tag::OBJECT));
        self.emit.branch(is, view, slow);
    }

    /// The place of element `index` of the array at `object`, when it has that many.
    fn list_element(&mut self, object: (u32, i16), index: Int, slow: Label) -> u32 {
        let vector = self.list(object.0, object.1);
        let (count, is, at) = (self.int(), self.int(), self.int());
        self.emit.load(I64, count, vector, list_layout().count as i16);
        self.emit.compare(IntCmpOp::ULt, is, index, Int::Reg(count));
        self.need(is, slow);
        self.emit.load(I64, count, vector, list_layout().address as i16);
        self.emit.int(IntBinOp::Mul, at, index, Int::Is(SIZE as i64));
        self.emit.int(IntBinOp::Add, at, Int::Reg(at), Int::Reg(count));
        at
    }

    /// The remembered typed array's kind and the address of its data, when it has element `index`.
    fn view_element(&mut self, object: (u32, i16), index: Int, site: i64, slow: Label) -> (u32, u32) {
        let known = self.known_view(object.0, object.1, site, slow);
        let (count, is, data, kind) = (self.int(), self.int(), self.int(), self.int());
        self.emit.load(I64, count, known, std::mem::offset_of!(ElementSite, length) as i16);
        self.emit.compare(IntCmpOp::ULt, is, index, Int::Reg(count));
        self.need(is, slow);
        self.emit.load(I64, data, known, std::mem::offset_of!(ElementSite, data) as i16);
        self.emit.load(I64, kind, known, std::mem::offset_of!(ElementSite, kind) as i16);
        (kind, data)
    }

    /// Starts the code for elements of `kind`, whose address it gives; what follows is for others.
    fn when_kind(&mut self, wanted: ElementKind, kind: u32, data: u32, index: Int) -> (u32, Label) {
        let (this, other) = (self.emit.label(), self.emit.label());
        let (is, at) = (self.int(), self.int());
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(kind), Int::Is(wanted as i64));
        self.emit.branch(is, this, other);
        self.emit.start(this);
        self.emit.int(IntBinOp::Shl, at, index, Int::Is(i64::from(wanted.size().trailing_zeros())));
        self.emit.int(IntBinOp::Add, at, Int::Reg(at), Int::Reg(data));
        (at, other)
    }

    /// Reads an element of an array or of the remembered typed array to the object's home, or goes
    /// to `slow` with nothing changed. Ends the block.
    fn read_element(&mut self, object: Operand, key: Operand, depth: usize, site: i64, number: Option<Operand>, slow: Label, done: Label) {
        let Some(place) = self.place(object, depth).filter(|_| self.kinds(object) & (1 << tag::ARRAY | 1 << tag::OBJECT) != 0) else {
            return self.emit.jump(slow);
        };
        let index = self.whole_or(key, depth + 1, slow);
        let home = self.home(depth);
        let (list, view) = (self.emit.label(), self.emit.label());
        self.by_kind_of_list(place, list, view, slow);

        self.emit.start(list);
        let at = self.list_element(place, index, slow);
        if let Some(number) = number {
            self.read_number((at, 0), number, slow);
        } else {
            let (tag, is) = (self.tag_of(at, 0), self.int());
            // Undefined may stand for a hole or an accessor, and the uses of the last variants are counted.
            self.emit.int(IntBinOp::Sub, tag, Int::Reg(tag), Int::Is(1));
            self.emit.compare(IntCmpOp::ULt, is, Int::Reg(tag), Int::Is(tag::STRING - 1));
            self.need(is, slow);
            self.copy_bytes((at, 0), (LOCALS, home));
        }
        self.emit.jump(done);

        self.emit.start(view);
        let (kind, data) = self.view_element(place, index, site, slow);
        for wanted in [ElementKind::Float64, ElementKind::Float32] {
            if matches!(number, Some(Operand::Whole { .. })) {
                break;
            }
            let (at, other) = self.when_kind(wanted, kind, data, index);
            let value = if let Some(Operand::Real(register)) = number { register } else { self.double() };
            match wanted {
                ElementKind::Float64 => self.emit.load_double(value, at, 0),
                _ => self.emit.load_single(value, at),
            }
            if number.is_none() {
                self.store_double(value, LOCALS, home);
            }
            self.emit.jump(done);
            self.emit.start(other);
        }
        for (wanted, width, mask) in [
            (ElementKind::Int32, I32, None),
            (ElementKind::Uint8, I8, Some(0xff)),
            (ElementKind::Uint8Clamped, I8, Some(0xff)),
            (ElementKind::Uint16, I16, Some(0xffff)),
            (ElementKind::Int16, I16, None),
            (ElementKind::Int8, I8, None),
        ] {
            let (at, other) = self.when_kind(wanted, kind, data, index);
            self.emit.load(width, at, at, 0);
            if let Some(mask) = mask {
                self.emit.int(IntBinOp::And, at, Int::Reg(at), Int::Is(mask));
            }
            match number {
                Some(Operand::Real(register)) => self.emit.int_to_double(register, Int::Reg(at)),
                Some(Operand::Whole { register, .. }) => self.emit.copy(register, Int::Reg(at)),
                _ => self.store_int(Int::Reg(at), LOCALS, home),
            }
            self.emit.jump(done);
            self.emit.start(other);
        }
        self.emit.jump(slow);
    }

    /// The same for a write.
    fn write_element(&mut self, object: Operand, key: Operand, value: Operand, depth: usize, site: i64, slow: Label, done: Label) {
        let kinds = self.kinds(value);
        let Some(place) = self.place(object, depth).filter(|_| self.kinds(object) & (1 << tag::ARRAY | 1 << tag::OBJECT) != 0) else {
            return self.emit.jump(slow);
        };
        if kinds & !COUNTED == 0 {
            return self.emit.jump(slow);
        }
        let index = self.whole_or(key, depth + 1, slow);
        let (list, view) = (self.emit.label(), self.emit.label());
        self.by_kind_of_list(place, list, view, slow);

        self.emit.start(list);
        let at = self.list_element(place, index, slow);
        self.heap_field(std::mem::offset_of!(crate::runtime::Heap, arrays_restricted), Int::Is(0), slow);
        let (tag, is) = (self.tag_of(at, 0), self.int());
        self.emit.int(IntBinOp::Sub, tag, Int::Reg(tag), Int::Is(1));
        self.emit.compare(IntCmpOp::ULt, is, Int::Reg(tag), Int::Is(tag::STRING - 1));
        self.need(is, slow);
        match self.place(value, depth + 2) {
            Some(from) => {
                if kinds & COUNTED != 0 {
                    let tag = self.tag_of(from.0, from.1);
                    self.emit.compare(IntCmpOp::SLt, is, Int::Reg(tag), Int::Is(tag::STRING));
                    self.need(is, slow);
                }
                self.copy_bytes(from, (at, 0));
            }
            None => self.store(value, at, 0),
        }
        self.emit.jump(done);

        self.emit.start(view);
        if kinds & NUMERIC == 0 {
            return self.emit.jump(slow);
        }
        let (kind, data) = self.view_element(place, index, site, slow);
        for wanted in [ElementKind::Float64, ElementKind::Float32] {
            let (at, other) = self.when_kind(wanted, kind, data, index);
            let from = self.real(value, depth + 2, slow);
            match wanted {
                ElementKind::Float64 => self.emit.store_double(from, at, 0),
                _ => {
                    let spare = self.double();
                    self.emit.store_single(from, spare, at);
                }
            }
            self.emit.jump(done);
            self.emit.start(other);
        }
        if kinds & INT == 0 {
            return self.emit.jump(slow);
        }
        for (wanted, width) in [
            (ElementKind::Int32, I32),
            (ElementKind::Uint8, I8),
            (ElementKind::Uint32, I32),
            (ElementKind::Uint16, I16),
            (ElementKind::Int16, I16),
            (ElementKind::Int8, I8),
        ] {
            let (at, other) = self.when_kind(wanted, kind, data, index);
            let from = match self.whole_or(value, depth + 2, slow) {
                Int::Reg(register) => register,
                constant => {
                    let register = self.int();
                    self.emit.copy(register, constant);
                    register
                }
            };
            self.emit.store_part(width, from, at);
            self.emit.jump(done);
            self.emit.start(other);
        }
        self.emit.jump(slow);
    }

    fn get_global(&mut self, name: Int, defined: bool, next: usize) {
        let out = self.bail();
        let number = self.wanted(next).map(|class| self.number_for(class));
        let site = super::one_more(&mut self.sites.globals);
        let (to, ok) = (self.result(), self.int());
        let (slow, done) = (self.emit.label(), self.emit.label());
        if let Int::Reg(to) = to {
            let at = self.global_property(site, slow);
            match number {
                Some(number) => self.read_number((at, 0), number, slow),
                None => {
                    let (tag, is) = (self.tag_of(at, 0), self.int());
                    for never in [tag::UNINIT, tag::UNDEFINED].into_iter().take(1 + usize::from(defined)) {
                        self.emit.compare(IntCmpOp::Ne, is, Int::Reg(tag), Int::Is(never));
                        self.need(is, slow);
                    }
                    self.copy_value((at, 0), (to, 0), ANY);
                }
            }
        }
        self.emit.jump(done);
        self.emit.start(slow);
        self.emit.call(helpers::get_global as *const () as usize, &[Int::Reg(CONTEXT), name, Int::Is(i64::from(defined)), to, Int::Is(site)], ok);
        self.need(ok, out);
        if let Some(number) = number {
            self.read_after(next, number);
        }
        self.emit.jump(done);
        self.emit.start(done);
        self.replace_top(number);
    }

    /// Copies the next element, when the value at `from` is the array iterator `site` remembers.
    fn step_array(&mut self, from: u32, to: u32, site: i64, slow: Label) {
        use crate::runtime::Heap;
        use crate::runtime::builtins::iterator::StepSite;
        let (known, word, is) = (self.int(), self.int(), self.int());
        let tag = self.tag_of(from, 0);
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(tag), Int::Is(tag::OBJECT));
        self.need(is, slow);
        self.emit.copy(known, Int::Is(site));
        for (seen, now) in [
            (std::mem::offset_of!(StepSite, iterators), std::mem::offset_of!(Heap, iterator_epoch)),
            (std::mem::offset_of!(StepSite, chain), std::mem::offset_of!(Heap, chain_epoch)),
            (std::mem::offset_of!(StepSite, all), std::mem::offset_of!(Heap, prop_epoch_all)),
        ] {
            self.emit.load(I64, word, known, seen as i16);
            self.heap_field(now, Int::Reg(word), slow);
        }
        let id = self.int();
        self.emit.load(I64, id, known, std::mem::offset_of!(StepSite, next_at) as i16);
        self.emit.compare(IntCmpOp::Ne, is, Int::Reg(id), Int::Is(0));
        self.need(is, slow);
        self.emit.load(I64, id, id, 0);
        self.emit.load(I64, word, known, std::mem::offset_of!(StepSite, next) as i16);
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(id), Int::Reg(word));
        self.need(is, slow);
        self.emit.load(I64, id, from, 8);
        self.emit.load(I64, word, known, std::mem::offset_of!(StepSite, iterator) as i16);
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(id), Int::Reg(word));
        self.need(is, slow);
        self.heap_field(std::mem::offset_of!(Heap, arrays_restricted), Int::Is(0), slow);
        // Where a value has its number is where the site has the array's.
        let list = self.list(known, std::mem::offset_of!(StepSite, array) as i16 - 8);
        let (place, at, element) = (self.int(), self.int(), self.int());
        self.emit.load(I64, place, known, std::mem::offset_of!(StepSite, at) as i16);
        self.emit.load(I64, at, place, 0);
        self.emit.load(I64, word, list, list_layout().count as i16);
        self.emit.compare(IntCmpOp::ULt, is, Int::Reg(at), Int::Reg(word));
        self.need(is, slow);
        self.emit.int(IntBinOp::Shl, element, Int::Reg(at), Int::Is(SIZE.ilog2() as i64));
        self.emit.load(I64, word, list, list_layout().address as i16);
        self.emit.int(IntBinOp::Add, element, Int::Reg(element), Int::Reg(word));
        // It may be a hole.
        let tag = self.tag_of(element, 0);
        self.emit.compare(IntCmpOp::Ne, is, Int::Reg(tag), Int::Is(tag::UNDEFINED));
        self.need(is, slow);
        self.emit.int(IntBinOp::Add, at, Int::Reg(at), Int::Is(1));
        self.emit.store(Int::Reg(at), place, 0);
        self.copy_value((element, 0), (to, 0), ANY);
    }

    /// The place of the global that `site` remembers.
    fn global_property(&mut self, site: i64, slow: Label) -> u32 {
        let layout = object_layout();
        let (known, object, word, seen, is) = (self.int(), self.int(), self.int(), self.int(), self.int());
        self.emit.copy(known, Int::Is(site));
        self.emit.load(I64, seen, known, std::mem::offset_of!(GlobalSite, epoch) as i16);
        self.heap_field(std::mem::offset_of!(crate::runtime::Heap, chain_epoch), Int::Reg(seen), slow);
        self.emit.load(I64, seen, known, std::mem::offset_of!(GlobalSite, keys) as i16);
        self.emit.compare(IntCmpOp::Ne, is, Int::Reg(seen), Int::Is(0));
        self.need(is, slow);
        self.emit.load(I64, word, CONTEXT, OBJECTS_AT);
        self.emit.load(I64, word, word, 0);
        self.emit.load(I64, object, known, std::mem::offset_of!(GlobalSite, holder) as i16);
        self.emit.int(IntBinOp::Add, object, Int::Reg(object), Int::Reg(word));
        self.emit.load(I64, word, object, layout.table as i16);
        self.emit.load(I64, word, word, layout.table_id as i16);
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(word), Int::Reg(seen));
        self.need(is, slow);
        let at = seen;
        self.emit.load(I64, at, known, std::mem::offset_of!(GlobalSite, at) as i16);
        self.emit.load(I64, word, object, layout.values as i16);
        self.emit.int(IntBinOp::Add, at, Int::Reg(at), Int::Reg(word));
        at
    }

    fn global_target(&mut self, name: Int, mode: i64) {
        let out = self.bail();
        let (to, ok) = (self.result(), self.int());
        self.emit.call(helpers::global_target as *const () as usize, &[Int::Reg(CONTEXT), name, Int::Is(mode), to], ok);
        self.need(ok, out);
    }

    fn push_constant(&mut self, index: usize, next: usize) -> Option<()> {
        let operand = match self.chunk.constants.get(index)? {
            ConstEntry::Bool(value) => Operand::Bool(*value),
            ConstEntry::Int(value) => i32::try_from(*value).map_or(Operand::Double(*value as f64), Operand::Int),
            ConstEntry::Float(value) => Operand::Double(*value),
            ConstEntry::String(_) => Operand::Text(index),
            ConstEntry::Null => Operand::Null,
            ConstEntry::Undefined => Operand::Undefined,
            ConstEntry::Uninit => Operand::Uninit,
            ConstEntry::Global(name) => {
                self.get_global(Int::Is(name as *const JsStr as i64), false, next);
                return Some(());
            }
            ConstEntry::Function(_) | ConstEntry::DynamicFunction(_) | ConstEntry::Code(_) => {
                // Locals may become cells: nothing may still be waiting to be read from them.
                self.settle_all();
                let out = self.bail();
                let (to, ok) = (self.result(), self.int());
                self.emit.call(helpers::closure as *const () as usize, &[Int::Reg(CONTEXT), Int::Is(self.chunk as *const BytecodeChunk as i64), Int::Is(index as i64), Int::Reg(LOCALS), to], ok);
                self.need(ok, out);
                self.emit.load(I64, CELLS, CONTEXT, CELLS_AT);
                if let Some(top) = self.state.stack.last_mut() {
                    *top = Operand::Home(ANY & !COUNTED & !NUMERIC & !BOOL);
                }
                return Some(());
            }
            _ => return None,
        };
        self.push(operand);
        Some(())
    }

    /// `CheckInit`: stops before the instruction when the top operand is an uninitialized binding.
    fn check_init(&mut self) -> Option<()> {
        let depth = self.state.stack.len();
        let top = *self.state.stack.last()?;
        let bit = 1 << tag::UNINIT;
        if self.kinds(top) & bit == 0 {
            return Some(());
        }
        let out = self.bail();
        match self.place(top, depth - 1) {
            Some((base, offset)) => {
                let (tag, is) = (self.tag_of(base, offset), self.int());
                self.emit.compare(IntCmpOp::Ne, is, Int::Reg(tag), Int::Is(tag::UNINIT));
                self.need(is, out);
            }
            None => {
                self.emit.jump(out);
                let dead = self.emit.label();
                self.emit.start(dead);
                return Some(());
            }
        }
        match top {
            Operand::Home(kinds) => self.state.stack[depth - 1] = Operand::Home(kinds & !bit),
            Operand::Local(slot) => self.state.kinds[slot] &= !bit,
            _ => {}
        }
        Some(())
    }

    // ---- Instructions ----

    /// Compiles the instruction at `self.pc`. `false` when nothing falls through to `next`.
    fn instruction(&mut self, next: usize) -> Option<bool> {
        let (chunk, pc) = (self.chunk, self.pc);
        let code = &chunk.code;
        let op = code[pc];
        if self.ints_taken.len() + self.doubles_taken.len() > MOST_REGISTERS as usize / 2 {
            self.take_registers();
            self.save();
            self.state.known.fill(None);
        }
        self.take_registers();
        self.way_out = None;
        let start = self.state.clone();
        if self.steady(pc) {
            return Some(true);
        }
        if let Some(known) = self.inline_at(pc) {
            self.known_call(known, operand(code, pc + 1, 1), next)?;
            return Some(true);
        }
        if always_stops(chunk, pc) {
            if op == 0x20 {
                self.leave();
            }
            self.settle_all();
            if matches!(op, 0x41 | 0x42 | 0x44 | 0x45) && next < code.len() {
                self.meet(next, pc);
            }
            self.save();
            let depth = self.state.stack.len();
            match op {
                0x20 => self.stop(Stop::Return, pc, depth),
                0x42 if next < code.len() => {
                    // Builtins that only compute need no interpreter.
                    let count = operand(code, pc + 1, 1);
                    let at = self.home(depth - count - 2);
                    let (native, call) = (self.emit.label(), self.emit.label());
                    let (tag, is) = (self.tag_of(LOCALS, at + SIZE as i16), self.int());
                    self.emit.compare(IntCmpOp::Eq, is, Int::Reg(tag), Int::Is(tag::BUILTIN));
                    self.emit.branch(is, native, call);
                    self.emit.start(native);
                    let base = self.address(LOCALS, at);
                    self.emit.call(helpers::call_builtin as *const () as usize, &[Int::Reg(CONTEXT), base, Int::Is(count as i64)], is);
                    self.emit.load(I64, CELLS, CONTEXT, CELLS_AT);
                    let after = self.label_at(next);
                    self.emit.branch(is, after, call);
                    self.emit.start(call);
                    let site = super::one_more(&mut self.sites.calls);
                    self.enter_known(next, count, site);
                    self.call_script(next, count, count + 2, helpers::call_script as *const () as usize, site);
                }
                0x44 if next < code.len() => {
                    let count = operand(code, pc + 1, 1);
                    let site = super::one_more(&mut self.sites.news);
                    self.call_script(next, count, count + 1, helpers::construct_script as *const () as usize, site);
                }
                0x42 | 0x44 => self.stop(Stop::Call, pc, depth),
                0x41 | 0x45 if next < code.len() && helpers::known_runs(operand(code, pc + 1, next - pc - 2) as u32) => {
                    let (id, count) = (operand(code, pc + 1, next - pc - 2), operand(code, next - 1, 1));
                    let (base, done, left) = (self.address(LOCALS, self.home(depth - count)), self.int(), self.emit.label());
                    let arguments = [Int::Reg(CONTEXT), base, Int::Is(id as i64), Int::Is(count as i64)];
                    self.emit.call(helpers::call_known as *const () as usize, &arguments, done);
                    self.emit.load(I64, CELLS, CONTEXT, CELLS_AT);
                    let after = self.label_at(next);
                    self.emit.branch(done, after, left);
                    self.emit.start(left);
                    self.stop(Stop::Interpret, pc, depth);
                }
                _ => self.stop(Stop::Interpret, pc, depth),
            }
            return Some(false);
        }
        let mut runs_on = true;
        match op {
            0x01 => self.push_constant(operand(code, pc + 1, 1), next)?,
            0x0f => self.push_constant(operand(code, pc + 1, 2), next)?,
            0x02 => {
                let value = self.pop()?;
                self.forget(value, self.state.stack.len());
            }
            0x03 => self.load_local(operand(code, pc + 1, 1))?,
            0x08 => self.load_local(operand(code, pc + 1, 2))?,
            0x04 => self.store_local(operand(code, pc + 1, 1))?,
            0x09 => self.store_local(operand(code, pc + 1, 2))?,
            0x05 => {
                if !self.state.this_checked {
                    let out = self.bail();
                    let (tag, is) = (self.tag_of(THIS, 0), self.int());
                    self.emit.int(IntBinOp::Sub, tag, Int::Reg(tag), Int::Is(tag::OBJECT));
                    self.emit.compare(IntCmpOp::ULt, is, Int::Reg(tag), Int::Is(tag::CELL - tag::OBJECT));
                    self.need(is, out);
                    self.state.this_checked = true;
                }
                self.push(Operand::This);
            }
            0x6f => {
                let returning = self.int();
                self.emit.load(I64, returning, CONTEXT, RETURNING_AT);
                self.emit.store(Int::Is(0), CONTEXT, RETURNING_AT);
                self.push(Operand::Flag(returning));
            }
            0x67 => {
                let home = self.home(self.state.stack.len());
                self.copy_value((TARGET, 0), (LOCALS, home), ANY);
                self.push(Operand::Home(ANY));
            }
            0x3d => self.defining = Some(self.bail()),
            0x70 => self.check_init()?,
            0x06 => {
                let depth = self.state.stack.len();
                let top = *self.state.stack.last()?;
                if let Operand::Home(kinds) = top {
                    self.copy_value((LOCALS, self.home(depth - 1)), (LOCALS, self.home(depth)), kinds);
                }
                self.push(top);
            }
            0x07 => self.swap()?,
            0x10..=0x13 | 0x15 => self.arithmetic(op)?,
            0x14 | 0x17 | 0x19..=0x1c | 0x2a | 0x2b => self.comparison(op)?,
            0x1e | 0x1f | 0x23..=0x26 => self.bits(op)?,
            0x27 => {
                self.push(Operand::Int(-1));
                self.bits(0x26)?;
            }
            0x18 => {
                let value = self.pop()?;
                let truth = match self.truth(value, self.state.stack.len()) {
                    Int::Is(truth) => Operand::Bool(truth == 0),
                    truth => {
                        let result = self.int();
                        self.emit.compare(IntCmpOp::Eq, result, truth, Int::Is(0));
                        Operand::Flag(result)
                    }
                };
                self.push(truth);
            }
            0x1d => {
                let depth = self.state.stack.len() - 1;
                let value = self.pop()?;
                let kinds = self.kinds(value);
                let from = self.pointer(value, depth);
                let (to, done) = (self.result(), self.int());
                let owned = Int::Is(owned(value, kinds, helpers::OWNS_FIRST));
                self.emit.call(helpers::type_of as *const () as usize, &[Int::Reg(CONTEXT), from, owned, to], done);
                if let Some(top) = self.state.stack.last_mut() {
                    *top = Operand::Home(STRING);
                }
            }
            0x74 | 0x75 => {
                let depth = self.state.stack.len() - 1;
                let value = self.pop()?;
                let kinds = self.kinds(value);
                let from = self.pointer(value, depth);
                let (to, done) = (self.result(), self.int());
                let owned = Int::Is(owned(value, kinds, helpers::OWNS_FIRST));
                let helper = if op == 0x75 { helpers::super_base_static as *const () as usize } else { helpers::super_base_instance as *const () as usize };
                let site = Int::Is(super::one_more(&mut self.sites.supers));
                self.emit.call(helper, &[Int::Reg(CONTEXT), from, owned, to, site], done);
            }
            0x69..=0x6b | 0x6d | 0x6e => self.unary(op)?,
            0x2d => {
                let slot = operand(code, pc + 1, 2);
                if self.shared.get(slot) == Some(&true) {
                    let (fresh, done) = (self.emit.label(), self.emit.label());
                    let (tag, is, cell) = (self.tag_of(LOCALS, local_at(slot)), self.int(), self.int());
                    self.emit.compare(IntCmpOp::Eq, is, Int::Reg(tag), Int::Is(tag::CELL));
                    self.emit.branch(is, fresh, done);
                    self.emit.start(fresh);
                    self.emit.load(I64, cell, LOCALS, local_at(slot) + 8);
                    self.emit.int(IntBinOp::Shl, cell, Int::Reg(cell), Int::Is(SIZE.ilog2() as i64));
                    self.emit.int(IntBinOp::Add, cell, Int::Reg(cell), Int::Reg(CELLS));
                    self.copy_value((cell, 0), (LOCALS, local_at(slot)), ANY);
                    self.emit.jump(done);
                    self.emit.start(done);
                }
            }
            0x31 | 0x65 => {
                self.go(target(code, pc)?);
                runs_on = false;
            }
            0x30 | 0x32 | 0x64 | 0x66 => {
                let to = target(code, pc)?;
                if next >= code.len() {
                    return None;
                }
                let value = self.pop()?;
                let depth = self.state.stack.len();
                if !(self.loose(to) && self.loose(next)) {
                    self.settle_all();
                }
                let condition = if matches!(op, 0x30 | 0x64) {
                    self.truth(value, depth)
                } else {
                    match self.place(value, depth) {
                        Some((base, offset)) => {
                            let (tag, some) = (self.tag_of(base, offset), self.int());
                            self.emit.compare(IntCmpOp::SGt, some, Int::Reg(tag), Int::Is(tag::NULL));
                            self.forget(value, depth);
                            Int::Reg(some)
                        }
                        None => Int::Is(i64::from(!matches!(value, Operand::Undefined | Operand::Null))),
                    }
                };
                let condition = match condition {
                    Int::Reg(register) => register,
                    constant => {
                        let register = self.int();
                        self.emit.copy(register, constant);
                        register
                    }
                };
                self.choose(condition, next, to);
                runs_on = false;
            }
            0x50 | 0x51 => {
                let helper = if op == 0x50 { helpers::new_object as *const () } else { helpers::new_array as *const () };
                let (to, ok) = (self.result(), self.int());
                self.emit.call(helper as usize, &[Int::Reg(CONTEXT), to], ok);
                if let Some(top) = self.state.stack.last_mut() {
                    *top = Operand::Home(ANY & !COUNTED & !NUMERIC);
                }
            }
            0x73 => {
                self.settle_all();
                let (taken, first) = (operand(code, pc + 1, 1), operand(code, pc + 2, 4));
                let names = self.constants.get(first..first + taken)?.as_ptr();
                let depth = self.state.stack.len() - taken;
                let (at, ok) = (self.address(LOCALS, self.home(depth)), self.int());
                let form = super::one_more(&mut self.sites.forms);
                let arguments = [Int::Reg(CONTEXT), at, Int::Is(taken as i64), Int::Is(names as i64), Int::Is(form)];
                self.emit.call(helpers::object_of as *const () as usize, &arguments, ok);
                self.state.stack.truncate(depth);
                self.push(Operand::Home(1 << tag::OBJECT));
            }
            0x5c => {
                self.settle_all();
                let (taken, total) = (operand(code, pc + 1, 1), operand(code, pc + 2, 2));
                let depth = self.state.stack.len() - taken;
                let (at, ok) = (self.address(LOCALS, self.home(depth)), self.int());
                self.emit.call(helpers::array_of as *const () as usize, &[Int::Reg(CONTEXT), at, Int::Is(taken as i64), Int::Is(total as i64)], ok);
                self.state.stack.truncate(depth);
                self.push(Operand::Home(ANY & !COUNTED & !NUMERIC));
            }
            0x5a => {
                let depth = self.state.stack.len() - 2;
                let out = self.bail();
                let (value, array) = (self.pop()?, *self.state.stack.last()?);
                let (from, target) = (self.pointer(value, depth + 1), self.pointer(array, depth));
                let ok = self.int();
                let owned = i64::from(matches!(value, Operand::Home(_)));
                self.emit.call(helpers::append as *const () as usize, &[Int::Reg(CONTEXT), target, from, Int::Is(owned)], ok);
                self.need(ok, out);
            }
            0x5b => {
                let depth = self.state.stack.len() - 1;
                let out = self.bail();
                let iterator = self.pop()?;
                let kinds = self.kinds(iterator);
                let from = self.pointer(iterator, depth);
                let (to, stepped) = (self.result(), self.int());
                let owned = Int::Is(owned(iterator, kinds, helpers::OWNS_FIRST));
                let room = self.address(LOCALS, self.home(self.layout.max_depth + 2));
                let site = super::one_more(&mut self.sites.steps);
                let (slow, done) = (self.emit.label(), self.emit.label());
                if let (Int::Reg(from), Int::Reg(to)) = (from, to) {
                    self.step_array(from, to, site, slow);
                    self.emit.copy(stepped, Int::Is(1));
                }
                self.emit.jump(done);
                self.emit.start(slow);
                self.emit.call(helpers::step_iterator as *const () as usize, &[Int::Reg(CONTEXT), from, owned, to, room, Int::Is(site)], stepped);
                self.emit.load(I64, CELLS, CONTEXT, CELLS_AT);
                let ran = self.int();
                self.emit.compare(IntCmpOp::Ne, ran, Int::Reg(stepped), Int::Is(helpers::NEEDS_FRAME));
                self.need(ran, out);
                self.emit.jump(done);
                self.emit.start(done);
                self.push(Operand::Flag(stepped));
            }
            0x4a..=0x4c => {
                let name = self.name(operand(code, pc + 1, 1 << (op - 0x4a)))?;
                self.get_global(name, true, next);
            }
            0x71 => {
                let name = self.name(operand(code, pc + 1, 4))?;
                self.global_target(name, i64::from(code[pc + 5]));
            }
            0x52 => self.get_property(self.name(operand(code, pc + 1, 1))?, next)?,
            0x57 => self.get_property(self.name(operand(code, pc + 1, 2))?, next)?,
            0x48 => self.get_property(self.name(operand(code, pc + 1, 4))?, next)?,
            0x53 | 0x58 | 0x49 => {
                let size = match op {
                    0x53 => 1,
                    0x58 => 2,
                    _ => 4,
                };
                let name = self.name(operand(code, pc + 1, size))?;
                let depth = self.state.stack.len() - 2;
                let defining = self.defining.take();
                let out = defining.unwrap_or_else(|| self.bail());
                let (object, value) = (self.pop()?, *self.state.stack.last()?);
                let target = self.pointer(object, depth + 1);
                let ok = self.int();
                let site = super::one_more(&mut self.sites.writes);
                let (slow, done) = (self.emit.label(), self.emit.label());
                match target {
                    Int::Reg(target) if defining.is_none() && self.kinds(object) & (1 << tag::OBJECT) != 0 => self.write_property(target, value, depth, site, slow, done),
                    _ => self.emit.jump(slow),
                }
                self.emit.start(slow);
                let (from, site) = (self.pointer(value, depth), Int::Is(site));
                let write = if defining.is_some() { helpers::define_property as *const () } else { helpers::set_property as *const () };
                self.emit.call(write as usize, &[Int::Reg(CONTEXT), target, name, from, site], ok);
                self.need(ok, out);
                self.emit.jump(done);
                self.emit.start(done);
                // Only an object can have been written to, and those need no letting go.
            }
            0x54 => {
                let depth = self.state.stack.len() - 2;
                let out = self.bail();
                let (key, object) = (self.pop()?, self.pop()?);
                let owned = owned(object, self.kinds(object), helpers::OWNS_FIRST) | owned(key, self.kinds(key), helpers::OWNS_SECOND);
                let site = super::one_more(&mut self.sites.elements);
                let (strange, slow, done) = (self.emit.label(), self.emit.label(), self.emit.label());
                let number = self.wanted(next).map(|class| self.number_for(class));
                self.read_element(object, key, depth, site, number, strange, done);
                self.emit.start(strange);
                match number {
                    Some(_) => self.emit.jump(slow),
                    None => self.read_character(object, key, depth, slow, done),
                }
                self.emit.start(slow);
                let (from, at) = (self.pointer(object, depth), self.pointer(key, depth + 1));
                let (to, ok) = (self.result(), self.int());
                self.emit.call(helpers::get_element as *const () as usize, &[Int::Reg(CONTEXT), from, at, Int::Is(owned), to, Int::Is(site)], ok);
                self.need(ok, out);
                if let Some(number) = number {
                    self.read_after(next, number);
                }
                self.emit.jump(done);
                self.emit.start(done);
                self.replace_top(number);
            }
            0x41 | 0x45 if operand(code, pc + 1, next - pc - 2) as u32 == helpers::private_access()[0] => {
                let depth = self.state.stack.len() - 2;
                let out = self.bail();
                let (key, object) = (self.pop()?, self.pop()?);
                let (kinds, owned) = (self.kinds(object), Int::Is(owned(key, self.kinds(key), helpers::OWNS_FIRST)));
                let (from, name) = (self.pointer(object, depth), self.pointer(key, depth + 1));
                let site = Int::Is(super::one_more(&mut self.sites.privates));
                let (to, ok) = (self.result(), self.int());
                if kinds & (1 << tag::OBJECT) == 0 {
                    return None;
                }
                self.emit.call(helpers::get_private as *const () as usize, &[Int::Reg(CONTEXT), from, name, owned, to, site], ok);
                self.need(ok, out);
            }
            0x41 | 0x45 => {
                let depth = self.state.stack.len() - 3;
                let out = self.bail();
                let (key, value, object) = (self.pop()?, self.pop()?, self.pop()?);
                let owned = Int::Is(owned(key, self.kinds(key), helpers::OWNS_FIRST));
                let (target, from, name) = (self.pointer(object, depth), self.pointer(value, depth + 1), self.pointer(key, depth + 2));
                let site = Int::Is(super::one_more(&mut self.sites.privates));
                let ok = self.int();
                self.emit.call(helpers::set_private as *const () as usize, &[Int::Reg(CONTEXT), target, name, from, owned, site], ok);
                self.need(ok, out);
                if let Operand::Home(_) = value {
                    self.copy_bytes((LOCALS, self.home(depth + 1)), (LOCALS, self.home(depth)));
                }
                self.push(value);
            }
            0x55 => {
                let depth = self.state.stack.len() - 3;
                let out = self.bail();
                let (value, key, object) = (self.pop()?, self.pop()?, self.pop()?);
                let owned = owned(object, self.kinds(object), helpers::OWNS_FIRST) | owned(key, self.kinds(key), helpers::OWNS_SECOND);
                let site = super::one_more(&mut self.sites.elements);
                let (slow, done) = (self.emit.label(), self.emit.label());
                self.write_element(object, key, value, depth, site, slow, done);
                self.emit.start(slow);
                let (target, at, from) = (self.pointer(object, depth), self.pointer(key, depth + 1), self.pointer(value, depth + 2));
                let ok = self.int();
                self.emit.call(helpers::set_element as *const () as usize, &[Int::Reg(CONTEXT), target, at, from, Int::Is(owned), Int::Is(site)], ok);
                self.need(ok, out);
                self.emit.jump(done);
                self.emit.start(done);
                if let Operand::Home(kinds) = value {
                    self.copy_bytes((LOCALS, self.home(depth + 2)), (LOCALS, self.home(depth)));
                }
                self.push(value);
            }
            _ => return None,
        }
        if let Some(label) = self.way_out.take() {
            self.exits.push(Exit { label, pc, state: start, wrong: None });
        }
        if runs_on && next >= code.len() {
            return Some(true);
        }
        Some(runs_on)
    }

    /// Enters the function `site` remembers when that is the one called; goes on for another one.
    fn enter_known(&mut self, next: usize, count: usize, site: i64) {
        let field = |at: usize| at as i16;
        let left = self.state.stack.len() - count - 2;
        let callee = self.home(left + 1);
        let (dynamic, fixed, maybe, enter, other) = (self.emit.label(), self.emit.label(), self.emit.label(), self.emit.label(), self.emit.label());
        let (known, is, id, one) = (self.int(), self.int(), self.int(), self.int());
        self.emit.copy(known, Int::Is(site));
        let tag = self.tag_of(LOCALS, callee);
        self.emit.load(I64, id, LOCALS, callee + 8);
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(tag), Int::Is(tag::DYNAMIC_FUNCTION));
        self.emit.branch(is, dynamic, maybe);
        self.emit.start(dynamic);
        let chunks = self.heap_word(function_layout().chunks);
        self.emit.int(IntBinOp::Shl, id, Int::Reg(id), Int::Is(3));
        self.emit.int(IntBinOp::Add, chunks, Int::Reg(chunks), Int::Reg(id));
        self.emit.load(I64, chunks, chunks, 0);
        self.emit.load(I64, one, known, field(std::mem::offset_of!(CallSite, chunk)));
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(chunks), Int::Reg(one));
        self.emit.branch(is, enter, other);
        self.emit.start(maybe);
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(tag), Int::Is(tag::FUNCTION));
        self.emit.branch(is, fixed, other);
        self.emit.start(fixed);
        self.emit.load(I64, one, known, field(std::mem::offset_of!(CallSite, function)));
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(id), Int::Reg(one));
        self.need(is, other);
        self.emit.load(I64, id, CONTEXT, PROGRAM_AT);
        self.emit.load(I64, one, known, field(std::mem::offset_of!(CallSite, program)));
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(id), Int::Reg(one));
        self.emit.branch(is, enter, other);
        self.emit.start(enter);
        self.emit.load(I64, one, known, field(std::mem::offset_of!(CallSite, door)));
        self.emit.load(I64, one, one, 0);
        let locals = self.address(LOCALS, self.home(left + 2));
        let out = self.int();
        self.emit.call_at(Int::Reg(one), &[Int::Reg(CONTEXT), locals, Int::Is(-1 - count as i64)], out);
        self.emit.load(I64, CELLS, CONTEXT, CELLS_AT);
        let (after, not, stopped) = (self.label_at(next), self.emit.label(), self.emit.label());
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(out), Int::Is(super::RETURNED));
        self.emit.branch(is, after, not);
        self.emit.start(not);
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(out), Int::Is(super::UNENTERED));
        self.emit.branch(is, other, stopped);
        self.emit.start(stopped);
        let at = self.address(LOCALS, self.home(left));
        self.emit.call(helpers::note_stop as *const () as usize, &[Int::Reg(CONTEXT), at, Int::Reg(out)], is);
        self.stop(Stop::Nested, next, left);
        self.emit.start(other);
    }

    /// Calls a script function from the code; the interpreter does it when `helper` cannot.
    fn call_script(&mut self, next: usize, count: usize, operands: usize, helper: usize, site: i64) {
        let depth = self.state.stack.len();
        let left = depth - operands;
        let base = self.address(LOCALS, self.home(left));
        let (result, is) = (self.int(), self.int());
        self.emit.call(helper, &[Int::Reg(CONTEXT), base, Int::Is(count as i64), Int::Is(site)], result);
        self.emit.load(I64, CELLS, CONTEXT, CELLS_AT);
        let (after, other, call, nested) = (self.label_at(next), self.emit.label(), self.emit.label(), self.emit.label());
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(result), Int::Is(helpers::CALLED));
        self.emit.branch(is, after, other);
        self.emit.start(other);
        self.emit.compare(IntCmpOp::Eq, is, Int::Reg(result), Int::Is(helpers::STOPPED));
        self.emit.branch(is, nested, call);
        self.emit.start(nested);
        self.stop(Stop::Nested, next, left);
        self.emit.start(call);
        self.stop(Stop::Call, self.pc, depth);
    }

    fn swap(&mut self) -> Option<()> {
        let low = self.state.stack.len().checked_sub(2)?;
        let (a, b) = (self.state.stack[low], self.state.stack[low + 1]);
        let (first, second) = ((LOCALS, self.home(low)), (LOCALS, self.home(low + 1)));
        match (a, b) {
            (Operand::Home(_), Operand::Home(_)) => {
                let (one, two) = (self.int(), self.int());
                for word in 0..WORDS {
                    self.emit.load(I64, one, first.0, first.1 + 8 * word);
                    self.emit.load(I64, two, second.0, second.1 + 8 * word);
                    self.emit.store(Int::Reg(two), first.0, first.1 + 8 * word);
                    self.emit.store(Int::Reg(one), second.0, second.1 + 8 * word);
                }
            }
            (Operand::Home(_), _) => self.copy_bytes(first, second),
            (_, Operand::Home(_)) => self.copy_bytes(second, first),
            _ => {}
        }
        self.state.stack.swap(low, low + 1);
        Some(())
    }
}

fn double_op(op: u8) -> FloatBinOp {
    match op {
        0x10 => FloatBinOp::FAdd,
        0x11 => FloatBinOp::FSub,
        0x12 => FloatBinOp::FMul,
        _ => FloatBinOp::FDiv,
    }
}

/// `bit` when a helper must let go of the operand.
fn owned(operand: Operand, kinds: Kinds, bit: i64) -> i64 {
    if matches!(operand, Operand::Home(_)) && kinds & COUNTED != 0 { bit } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_are_the_variants_first_byte() {
        // SAFETY: `Value` starts with its variant's number.
        let tag = |value: Value| i64::from(unsafe { *(&raw const value).cast::<u8>() });
        let pairs = [
            (Value::Undefined, tag::UNDEFINED),
            (Value::Null, tag::NULL),
            (Value::Bool(true), tag::BOOL),
            (Value::Int(1), tag::INT),
            (Value::Number(0.5), tag::NUMBER),
            (Value::Symbol(1), tag::SYMBOL),
            (Value::Object(1), tag::OBJECT),
            (Value::Builtin(1), tag::BUILTIN),
            (Value::Cell(1), tag::CELL),
            (Value::Uninit, tag::UNINIT),
            (Value::String("a".into()), tag::STRING),
            (Value::BigInt("1".into()), tag::BIGINT),
            (Value::BoundBuiltin(false, 1, Box::new(Value::Null)), 20),
        ];
        for (value, expected) in pairs {
            assert_eq!(tag(value.clone()), expected, "{value:?}");
        }
    }

    #[test]
    fn private_fields_in_compiled_code_stay_with_their_class() {
        let (printed, _) = crate::realm::probe::run(
            "const make = () => class { #n = 1; get(o) { return o.#n; } set(o, v) { return o.#n = v; } };
            const A = make(), B = make(), a = new A(), b = new B(), out = [];
            for (let i = 0; i < 900; i++) { a.set(a, i); a.get(a); b.get(b); }
            for (const f of [() => a.get(b), () => b.set(a, 1), () => a.get(a), () => b.get(b)]) { try { out.push(f()); } catch (e) { out.push(e.name); } }
            Object.freeze(a); a.set(a, 'kept'); out.push(a.get(a));
            return out.join();",
        );
        assert_eq!(printed, "TypeError,TypeError,899,1,kept");
    }

    #[test]
    fn computed_text_keys_in_compiled_code_respect_the_object() {
        let (printed, _) = crate::realm::probe::run(
            "const write = (o, k, v) => { o[k] = v; return o[k]; }, out = [];
            for (let i = 0; i < 900; i++) write({}, 'k' + i % 9, i);
            const frozen = Object.freeze({ a: 1 }), child = Object.create(frozen), log = [];
            const seen = new Proxy({}, { set(t, k, v) { log.push(k); t[k] = v; return true; } });
            out.push(write(frozen, 'a', 2), write(child, 'a', 3), write(seen, 'p', 4), write({}, 'q', 5));
            const guarded = { get g() { return 'got'; } };
            out.push(write(guarded, 'g', 6), log.join(), write([1, 2], 'length', 1), write({ b: 1 }, 'b', 7));
            return out.join();",
        );
        assert_eq!(printed, "1,1,4,5,got,p,1,7");
    }

    #[test]
    fn loops_step_generators_as_their_next_would() {
        let (printed, _) = crate::realm::probe::run(
            "const out = [], square = x => x * x;
            function* count(n) { for (let i = 0; i < n; i++) yield i; }
            function* calls(n) { try { for (let i = 0; i < n; i++) yield square(i); } finally { out.push('end'); } }
            function* inner(n) { yield* count(n); const last = yield* (function* () { return 5; })(); yield last; }
            function* throws() { yield 1; throw new Error('stop'); }
            const sum = it => { let s = 0; for (const v of it) s += v; return s; };
            out.push(sum(count(900)), sum(calls(900)), sum(inner(900)));
            let n = 0; for (const v of calls(1e9)) if (++n > 900) break;
            try { for (const v of throws()) n++; } catch (e) { out.push(e.message, n); }
            const own = count(3); own.next = () => ({ done: true }); out.push(sum(own));
            const half = count(5); half.next(); out.push(sum(half), JSON.stringify(half.next()));
            return out.join();",
        );
        assert_eq!(printed, "end,404550,242595150,404555,end,stop,902,0,10,{\"done\":true}");
    }

    #[test]
    fn elements_in_compiled_code_follow_holes_kinds_and_buffers() {
        let (printed, _) = crate::realm::probe::run(
            "const out = [], read = (a, i) => a[i], write = (a, i, v) => { a[i] = v; }, size = a => a.length;
            const holes = [1, , 3], frozen = Object.freeze([1]), own = [1, 2];
            Object.defineProperty(own, 1, { get: () => 'got' });
            const bytes = new Uint8Array(2), clamped = new Uint8ClampedArray(2), floats = new Float32Array(2);
            const buffer = new ArrayBuffer(16, { maxByteLength: 64 }), wide = new Float64Array(buffer);
            let sizes = 0;
            for (let i = 0; i < 1200; i++) {
                write(bytes, 0, i); write(clamped, 0, i); write(floats, 0, i + 0.1); write(frozen, 0, i);
                if (i === 800) buffer.resize(64);
                if (i === 1000) buffer.resize(8);
                write(wide, 1, i);
                sizes += size(wide) + size(holes);
                if (read(holes, 1) !== undefined || read(own, 1) !== 'got' || read(wide, 1) !== (i < 1000 ? i : undefined)) out.push(i);
            }
            out.push(bytes[0], clamped[0], floats[0] === Math.fround(1199.1), frozen[0], sizes);
            return out.join();",
        );
        assert_eq!(printed, "175,255,true,1,7000");
    }

    #[test]
    fn functions_entered_directly_act_like_framed_ones() {
        let (printed, _) = crate::realm::probe::run(
            "const len = a => a.length, two = (a, b) => a + ',' + b, who = function () { return typeof this; };
            class P { constructor(a) { const f = () => new.target === P; this.a = a; this.f = f(); } }
            const stop = i => { if (i % 7 === 3) throw i; return i; }, deep = i => { try { return stop(i) + stop(i + 1); } catch (e) { return 'e' + e; } };
            const far = new Array(4e9), out = [];
            for (let i = 0; i < 900; i++) { out.length = 0; let n = i; const next = () => ++n; next();
                out.push(len([1, 2]), len(far), two(1), two(1, 2, 3), who.call(5), new P(i).f, next() - i, deep(i)); }
            return out.join(' ');",
        );
        assert_eq!(printed, "2 4000000000 1,undefined 1,2 object true 2 e899");
    }

    #[test]
    fn loop_locals_change_kind_in_compiled_code() {
        let (printed, _) = crate::realm::probe::run(
            "const up = (n, x) => { let s = x; for (let i = 0; i < n; i++) s += x; return s; };
            for (let i = 0; i < 900; i++) up(3, 1);
            let big = 2147483000, text = 0, zero = 0, a = 1, b = 2.5, caught = 0;
            for (let i = 0; i < 901; i++) { big++; if (i === 890) text = 'a' + text; if (i < 893) text += i; zero = -zero; const t = a; a = b; b = t;
                try { if (i % 300 === 3) throw i; caught -= 1; } catch (e) { caught += e; } }
            return [up(2, .5), up(2, 'z'), up(1), up('2', 1), big, text.length, text.slice(-9), 1 / zero, a, b, caught].join(' ');",
        );
        assert_eq!(printed, "1.5 zzz NaN 3 2147483901 16 890891892 -Infinity 2.5 1 11");
    }
}
