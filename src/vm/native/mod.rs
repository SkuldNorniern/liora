//! Machine code for functions that run often.
//!
//! A hot function's bytecode becomes MIR and Lamina's runtime encoder turns that into machine
//! code. The code works on the interpreter's own frame: locals and operands stay where the
//! interpreter keeps them, so at any instruction it can stop and the interpreter goes on from
//! there. It stops for what it has no code for, for operands of a kind it did not expect, for
//! calls and returns, and when its fuel runs out so interrupts and collections get their turn.
//! It never runs script or a collection itself.

mod compile;
mod emit;
mod helpers;
mod loops;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use lamina::runtime::ExecutableMemory;

use compile::Note;
use super::types::Program;
use crate::ir::bytecode::{BytecodeChunk, ConstEntry};
use crate::runtime::heap::objects::Form;
use crate::runtime::heap::layout::{CallSite, ElementSite, GlobalSite, NewSite, PrivateSite, SuperSite};
use crate::runtime::heap::shapes::{Site, WriteSite};
use crate::runtime::{Heap, Value};

/// Calls and loop turns after which a small function is compiled.
const HOT: u32 = 400;
/// A larger one has to be hotter, once more for each of these bytes: it costs more to compile.
const SMALL: usize = 128;
/// After a wrong guess code is made again once this many times what it took has gone by.
const REST: u32 = 8;

/// `HOT`, or what `LIORA_JIT_HOT` says; 1 compiles everything.
fn hot() -> u32 {
    static CHOSEN: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *CHOSEN.get_or_init(|| std::env::var("LIORA_JIT_HOT").ok().and_then(|text| text.parse().ok()).unwrap_or(HOT))
}
/// Loop turns and calls between two looks at interrupts and the heap's size.
pub(super) const FUEL: i64 = 20_000;

/// What compiled code works with; it knows the layout.
#[repr(C)]
pub(super) struct Context {
    pub heap: *mut Heap,
    pub fuel: i64,
    pub this: *const Value,
    pub new_target: *const Value,
    /// Whether a generator goes on to return, not after its `yield`.
    pub returning: i64,
    /// The function about to be entered directly is one that reads `new.target`, for a `new`.
    pub constructs: i64,
    /// The code is a generator's that runs for a loop: it has no frame to call anything from.
    pub within_generator: bool,
    pub cells: *const Value,
    /// The place that holds the address of the heap's objects.
    pub objects: *const *const u8,
    /// The same for its arrays.
    pub arrays: *const *const u8,
    pub program: *const Program,
    /// What a builtin asked for instead of giving a value: the code stopped at its call, whose
    /// operands are still there.
    pub asked: Option<Asked>,
    /// Calls that may still nest inside the code, none when each has to be a frame at once.
    pub levels: i64,
    /// Where the room of the interpreter's stack ends.
    pub end: *const Value,
    /// Calls inside the code that stopped before they returned, the innermost first.
    pub stopped: Vec<Stopped>,
}

/// A call compiled code made itself and that did not return: it needs a frame after all.
pub(super) struct Stopped {
    pub callee: Value,
    pub chunk: *const BytecodeChunk,
    pub this_value: Value,
    pub new_object: Option<usize>,
    pub locals: *const Value,
    pub stop: Stop,
    pub pc: usize,
    pub depth: usize,
}

/// How a builtin called by compiled code ended when it gave no value.
pub(super) enum Asked {
    Error(crate::runtime::builtins::BuiltinError),
    /// A panic must not unwind through compiled code: it goes on after it.
    Panic(Box<dyn std::any::Any + Send>),
}

/// Why compiled code stopped, before the instruction it stopped at.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Stop {
    /// The interpreter runs this instruction.
    Interpret,
    Fuel,
    Call,
    Return,
    /// A call in the code stopped. The place is the one after it, without its operands.
    Nested,
}

type Entry = unsafe extern "C" fn(*mut Context, *mut Value, i64) -> i64;

type Kept<T> = Vec<Box<std::cell::UnsafeCell<T>>>;

#[derive(Default)]
pub(super) struct Sites {
    reads: Kept<Site>,
    writes: Kept<WriteSite>,
    globals: Kept<GlobalSite>,
    news: Kept<NewSite>,
    elements: Kept<ElementSite>,
    privates: Kept<PrivateSite>,
    supers: Kept<SuperSite>,
    steps: Kept<crate::runtime::builtins::iterator::StepSite>,
    calls: Kept<CallSite>,
    forms: Kept<Form>,
}

/// The address of one more site.
fn one_more<T: Default>(sites: &mut Kept<T>) -> i64 {
    let site = Box::<std::cell::UnsafeCell<T>>::default();
    let address = site.get() as i64;
    sites.push(site);
    address
}

pub(super) struct Code {
    _memory: ExecutableMemory,
    /// What the code remembers of its reads; it has their addresses.
    _sites: Sites,
    entry: Entry,
    /// Where the code can be entered: `(pc, operands on the stack there)`, by pc.
    entries: Vec<(u32, u32)>,
    pub max_depth: usize,
    pub num_locals: usize,
    pub params: usize,
    /// The function shares variables with those around it.
    pub captures: bool,
    /// The code can be entered with [`Code::enter`].
    pub direct: bool,
    /// Of `direct` code: it wants [`Context::constructs`].
    pub reads_target: bool,
    /// A call needs nothing but its arguments in the first locals.
    pub plain_call: bool,
    /// The same for `new`.
    pub plain_construct: bool,
    /// The chunk's constants as values; the code has their addresses.
    _constants: Box<[Value]>,
    wrong: Box<Wrong>,
    /// Has the entry of the newest code.
    door: Rc<Cell<usize>>,
}

/// The guesses of older code that were wrong.
#[derive(Default)]
pub(super) struct Wrong {
    levels: Box<[Cell<u8>]>,
    /// Reads give doubles unless something says otherwise.
    doubles: Cell<bool>,
    /// Reads that give no numbers, or all of them.
    strange: RefCell<Option<Vec<usize>>>,
    any: Cell<bool>,
}

impl Wrong {
    fn new(chunk: &BytecodeChunk) -> Self {
        let doubles = chunk.constants.iter().any(|constant| matches!(constant, ConstEntry::Float(_)));
        Self { doubles: Cell::new(doubles), levels: vec![Cell::new(0); chunk.num_locals as usize].into(), strange: RefCell::new(Some(Vec::new())), ..Self::default() }
    }

    /// What code after this one, the `tries`th, knows.
    fn next(&self, tries: usize) -> Self {
        let levels = if tries < MOST_TRIES { self.levels.clone() } else { vec![Cell::new(u8::MAX); self.levels.len()].into() };
        let strange = if tries < MOST_TRIES / 2 { self.strange.borrow().clone() } else { None };
        Self { levels, doubles: self.doubles.clone(), strange: RefCell::new(strange), any: Cell::new(false) }
    }

    fn levels(&self) -> Vec<u8> {
        self.levels.iter().map(Cell::get).collect()
    }

    fn wants_doubles(&self) -> bool {
        self.doubles.get()
    }

    fn is_strange(&self, pc: usize) -> bool {
        self.strange.borrow().as_ref().is_none_or(|strange| strange.contains(&pc))
    }

    fn note(&self, note: Note) {
        if self.any.replace(true) {
            return;
        }
        match note {
            Note::Local(slot) => self.levels[slot].set(self.levels[slot].get().saturating_add(1)),
            Note::Int => self.doubles.set(true),
            Note::Number(pc) => {
                if let Some(strange) = &mut *self.strange.borrow_mut() {
                    strange.push(pc);
                }
            }
        }
    }
}

/// The `new.target` of a call.
const NOTHING: &Value = &Value::Undefined;

/// What directly entered code gives when it returned, with its value where `this` was.
pub(super) const RETURNED: i64 = 3 << 56;
/// The same when it did nothing.
pub(super) const UNENTERED: i64 = -1;

/// Splits what the code gave: `(why, pc, operands on the stack)`.
#[inline(always)]
fn stopped_at(out: i64) -> (Stop, usize, usize) {
    let stop = match out >> 56 {
        0 => Stop::Interpret,
        1 => Stop::Fuel,
        2 => Stop::Call,
        3 => Stop::Return,
        _ => Stop::Nested,
    };
    (stop, (out & 0xffff_ffff) as usize, ((out >> 32) & 0xff_ffff) as usize)
}

impl Code {
    /// Enters the function from its beginning, which makes and clears its own frame. `at` holds
    /// `this`, the function and `count` arguments, no more than there are parameters.
    ///
    /// # Safety
    /// The code is `direct`, and that of the function at `at`.
    #[inline(always)]
    pub unsafe fn enter(&self, context: *mut Context, at: *mut Value, count: usize) -> i64 {
        unsafe { (self.entry)(context, at.add(2), -1 - count as i64) }
    }

    /// The operands on the stack at `pc`, when the code can be entered there.
    #[inline(always)]
    pub fn depth_at(&self, pc: usize) -> Option<usize> {
        if pc == 0 {
            return Some(0);
        }
        let at = self.entries.binary_search_by_key(&(pc as u32), |entry| entry.0).ok()?;
        Some(self.entries[at].1 as usize)
    }

    /// Runs from `pc` until the code stops: `(why, pc, operands on the stack)`.
    ///
    /// # Safety
    /// `pc` is an entry with its operands above the locals at `locals`, there is room for
    /// `max_depth` operands, and the operands belong to the code until it returns.
    #[inline(always)]
    pub unsafe fn run(&self, context: &mut Context, locals: *mut Value, pc: usize) -> (Stop, usize, usize) {
        let out = unsafe { (self.entry)(context, locals, pc as i64) };
        stopped_at(out)
    }
}

/// After this many compiles, no more guesses.
const MOST_TRIES: usize = 12;

/// A function's machine code, or how far it is from having any.
#[derive(Default)]
pub struct Native {
    heat: Cell<u32>,
    /// The heat a large function waits for, 0 when that is not known yet.
    wanted: Cell<u32>,
    tried: Cell<bool>,
    /// Until when code with a wrong guess stays.
    rests: Cell<Option<std::time::Instant>>,
    code: Cell<Option<std::ptr::NonNull<Code>>>,
    /// Older code may still be running.
    kept: RefCell<Vec<Box<Code>>>,
}

impl Clone for Native {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl std::fmt::Debug for Native {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Native({})", self.heat.get())
    }
}

impl Native {
    /// Counts a call or a loop turn.
    #[inline(always)]
    pub(super) fn warm(&self) {
        self.heat.set(self.heat.get().saturating_add(1));
    }

    /// Hot, and compiling it was not tried yet.
    #[inline(always)]
    pub(super) fn is_due(&self) -> bool {
        !self.tried.get() && self.heat.get() >= hot().max(self.wanted.get())
    }

    #[inline(always)]
    pub(super) fn code(&self) -> Option<&Code> {
        // SAFETY: it is in `kept`, which only grows.
        self.code.get().map(|code| unsafe { &*code.as_ptr() })
    }

    /// Whether the interpreter should hand over at `pc`.
    #[inline(always)]
    pub(super) fn takes_over(&self, pc: usize) -> bool {
        self.code().is_some_and(|code| code.depth_at(pc).is_some())
    }

    #[inline(always)]
    pub(super) fn is_wrong(&self) -> bool {
        self.code().is_some_and(|code| code.wrong.any.get()) && self.rests.get().is_none_or(|until| std::time::Instant::now() >= until)
    }

    #[cold]
    pub(super) fn compile(&self, chunk: &BytecodeChunk, program: &Program, heap: &Heap, values: &[Value]) {
        // At 1 everything is to be compiled at once.
        let patient = hot() > 1;
        if patient && !self.tried.get() && self.wanted.get() == 0 {
            let times = u32::try_from(chunk.code.len() / SMALL).unwrap_or(u32::MAX);
            self.wanted.set(hot().saturating_mul(times.max(1)));
            if !self.is_due() {
                return;
            }
        }
        self.tried.set(true);
        let captured = |constant: &ConstEntry| match constant {
            ConstEntry::Function(index) => program.chunks.captured_names(*index),
            ConstEntry::DynamicFunction(index) => heap.dynamic_chunks.get(*index).map(|chunk| chunk.captured_names.clone()),
            ConstEntry::Code(code) => Some(code.captured_names.clone()),
            _ => None,
        };
        let mut kept = self.kept.borrow_mut();
        let began = std::time::Instant::now();
        let wrong = kept.last().map_or_else(|| Wrong::new(chunk), |code| code.wrong.next(kept.len()));
        let code = compile::compile(chunk, &captured, values, heap, Box::new(wrong));
        log(|| format!("{} {} bytes in {:?} -> {}", chunk.declared_name().unwrap_or_default(), chunk.code.len(), began.elapsed(), if code.is_some() { "ok" } else { "no" }));
        if patient {
            self.rests.set(Some(std::time::Instant::now() + began.elapsed() * REST));
        }
        let Some(mut code) = code.map(Box::new) else { return };
        if let Some(older) = kept.last() {
            code.door = Rc::clone(&older.door);
        }
        code.door.set(code.entry as usize);
        kept.push(code);
        self.code.set(kept.last().map(|code| std::ptr::NonNull::from(&**code)));
    }
}

/// Tells what was compiled and why not, when `LIORA_JIT_LOG` is set.
fn log(line: impl FnOnce() -> String) {
    static WANTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *WANTED.get_or_init(|| std::env::var_os("LIORA_JIT_LOG").is_some()) {
        eprintln!("native: {}", line());
    }
}

/// Whether functions may be compiled at all.
pub(super) fn allowed() -> bool {
    static ALLOWED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ALLOWED.get_or_init(|| {
        cfg!(any(target_arch = "x86_64", target_arch = "aarch64"))
            && std::env::var_os("LIORA_JIT").is_none_or(|value| value != "0")
    })
}

pub(super) enum Called {
    Value(Value),
    Stopped,
    Refused,
}

/// Calls the script function at `at + 1`, with its receiver before it and `count` arguments after.
/// SAFETY: they are followed by the room that `context.end` tells of.
pub(super) unsafe fn call(context: &mut Context, at: *mut Value, count: usize) -> Called {
    unsafe {
        match helpers::call_script(context, at, count as i64, std::ptr::null_mut()) {
            helpers::CALLED => Called::Value(at.read()),
            helpers::STOPPED => Called::Stopped,
            _ => Called::Refused,
        }
    }
}
