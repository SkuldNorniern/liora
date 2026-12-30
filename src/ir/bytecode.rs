use crate::runtime::JsStr;
use std::cell::OnceCell;
#[derive(Debug, Clone)]
pub struct ExceptionHandler {
    pub try_start: u32,
    pub try_end: u32,
    pub handler_pc: u32,
    pub catch_slot: u32,
    pub is_finally: bool,
}

#[derive(Debug, Clone, Default)]
pub struct BytecodeChunk {
    pub code: Box<[u8]>,
    pub constants: Box<[ConstEntry]>,
    pub num_locals: u32,
    /// The local variables and their slots, sorted by name.
    pub named_locals: Box<[(JsStr, u32)]>,
    pub mapped_arguments_slots: Box<[Option<u32>]>,
    pub captured_names: Box<[JsStr]>,
    pub rest_param_index: Option<u32>,
    /// The first locals, which take the arguments; further arguments have no local.
    pub param_slots: u32,
    pub handlers: Box<[ExceptionHandler]>,
    pub arguments_slot: Option<u32>,
    pub is_generator: bool,
    pub is_async: bool,
    /// An arrow function or a method: it cannot be constructed.
    pub no_construct: bool,
    /// The constructor of a class with a parent.
    pub derived_constructor: bool,
    /// A class constructor: calling it without `new` throws.
    pub class_constructor: bool,
    pub positions: Positions,
    /// For each direct `eval` call (by pc): the block-scoped bindings
    /// visible there, as (source name, slot name).
    pub eval_scopes: Box<[EvalSite]>,
    /// For each call instruction (by pc): its callee's source text, for errors.
    pub callee_names: Box<[(u32, JsStr)]>,
    /// Strict mode code: failed assignments and deletions throw.
    pub is_strict: bool,
    /// Its `arguments` object is unmapped: strict code or parameters that are not simple.
    pub unmapped_arguments: bool,
    /// Byte range of the function in its source text, for `toString`.
    pub source_span: Option<FunctionSource>,
    /// The function's `name` when it is not the one its own text shows.
    pub given_name: Option<std::rc::Rc<str>>,
    /// The function's `length`.
    pub length: u32,
    /// Where each captured variable is in the enclosing function's locals and
    /// in this one's, worked out when the first closure is made.
    pub capture_slots: OnceCell<Box<[(Option<u32>, u32)]>>,
    /// How to make its code, when that waits for the first call: then this only stands for the
    /// function, and `code` is empty.
    pub later: Option<Box<LaterCode>>,
    /// A generator whose parameters take code to bind: that runs when it is called.
    pub binds_first: bool,
    /// Its machine code, once it runs often.
    pub native: crate::vm::native::Native,
}

/// A direct `eval` call: its pc, what the code around lets it use, its names, and the lexical ones.
pub type EvalSite = (u32, u8, Vec<(String, String)>, Vec<String>, Vec<String>, Vec<String>);

/// What the code around a direct `eval` lets its code use.
pub const EVAL_SUPER_PROPERTY: u8 = 1;
pub const EVAL_NEW_TARGET: u8 = 2;
pub const EVAL_IN_PARAMS: u8 = 4;
/// With `EVAL_SUPER_PROPERTY`: what `super` means to the code around.
pub const EVAL_HOME_OBJECT: u8 = 16;
pub const EVAL_STATIC_HOME: u8 = 32;
pub const EVAL_NO_PARENT: u8 = 64;
/// The code around is a field initializer, where `arguments` is a syntax error.
pub const EVAL_FIELD_VALUE: u8 = 128;
/// The function has an `arguments` binding of its own: its object, or a parameter of that name.
pub const EVAL_ARGUMENTS_BINDING: u8 = 8;

/// A function whose code is made when it is first called.
#[derive(Debug, Clone)]
pub struct LaterCode {
    pub text: crate::frontend::later::LaterText,
    /// It is a function declaration.
    pub declared: bool,
    /// It is a function expression that sees itself under its name.
    pub names_itself: bool,
    /// Captured variables that were uninitialized or constant where the function was made.
    pub flags: Box<[(JsStr, u8)]>,
    pub made: OnceCell<std::rc::Rc<BytecodeChunk>>,
}

/// Source positions: `(pc, line, column)` where an instruction from a new source location starts,
/// ascending by `pc`. They are only read for errors, so each is kept as its distance from the one
/// before, seven bits to a byte.
#[derive(Clone, Debug, Default)]
pub struct Positions(Box<[u8]>);

impl Positions {
    pub fn iter(&self) -> impl Iterator<Item = (u32, u32, u32)> + '_ {
        let mut bytes = self.0.iter();
        let mut at = (0u32, 0u32, 0u32);
        std::iter::from_fn(move || {
            let mut number = || {
                let (mut value, mut shift) = (0u32, 0);
                loop {
                    let byte = *bytes.next()?;
                    value |= u32::from(byte & 0x7f).checked_shl(shift).unwrap_or(0);
                    shift += 7;
                    if byte < 0x80 {
                        return Some(value);
                    }
                }
            };
            let signed = |value: u32| (value >> 1) ^ (value & 1).wrapping_neg();
            at.0 = at.0.wrapping_add(number()?);
            at.1 = at.1.wrapping_add(signed(number()?));
            at.2 = at.2.wrapping_add(signed(number()?));
            Some(at)
        })
    }
}

impl From<Vec<(u32, u32, u32)>> for Positions {
    fn from(positions: Vec<(u32, u32, u32)>) -> Self {
        let mut bytes = Vec::with_capacity(positions.len() * 4);
        let mut number = |mut value: u32| {
            while value >= 0x80 {
                bytes.push(value as u8 | 0x80);
                value >>= 7;
            }
            bytes.push(value as u8);
        };
        let signed = |from: u32, to: u32| {
            let step = to.wrapping_sub(from) as i32;
            ((step << 1) ^ (step >> 31)) as u32
        };
        let mut last = (0, 0, 0);
        for at in positions {
            number(at.0.wrapping_sub(last.0));
            number(signed(last.1, at.1));
            number(signed(last.2, at.2));
            last = at;
        }
        Self(bytes.into())
    }
}

/// Where a function's text is: a byte range of the script it came from.
#[derive(Debug, Clone)]
pub struct FunctionSource {
    pub start: u32,
    pub end: u32,
    /// The whole script, shared by its functions; set once compiled.
    pub text: Option<std::rc::Rc<str>>,
    /// Engine-provided code: its text is kept for diagnostics, but `toString`
    /// shows it as native code.
    pub native: bool,
}

impl BytecodeChunk {
    /// The captured variables as (slot in `outer`, slot here). Only the function
    /// around it makes closures of this code, so `outer` is always the same.
    pub fn capture_slots(&self, outer: &BytecodeChunk) -> &[(Option<u32>, u32)] {
        self.capture_slots.get_or_init(|| {
            // Code still to be made gets its own slots with it.
            let own = |name: &JsStr| if self.later.is_some() { Some(0) } else { self.slot_named(name) };
            self.captured_names.iter().filter_map(|name| Some((outer.slot_named(name), own(name)?))).collect()
        })
    }

    /// The slot of the local variable `name`.
    pub fn slot_named(&self, name: &str) -> Option<u32> {
        let at = self.named_locals.binary_search_by(|(local, _)| local.as_str().cmp(name)).ok()?;
        Some(self.named_locals[at].1)
    }

    /// Which of `Heap::special_functions` it is: a generator, an async generator or async.
    pub fn special_kind(&self) -> Option<usize> {
        match (self.is_generator, self.is_async) {
            (true, false) => Some(0),
            (true, true) => Some(1),
            (false, true) => Some(2),
            (false, false) => None,
        }
    }

    /// Whether a function of this code starts with a `prototype` object.
    pub fn has_prototype(&self) -> bool {
        self.is_generator || !(self.is_async || self.no_construct)
    }
}

impl FunctionSource {
    /// The function's own text, when known.
    pub fn function_text(&self) -> Option<&str> {
        self.text.as_deref()?.get(self.start as usize..self.end as usize)
    }
}

/// Gives the compiled `chunks` their script's text.
pub fn attach_source<'a>(chunks: impl IntoIterator<Item = &'a mut BytecodeChunk>, text: &std::rc::Rc<str>) {
    for chunk in chunks {
        if let Some(source) = chunk.source_span.as_mut() {
            if source.text.is_none() {
                source.text = Some(std::rc::Rc::clone(text));
            }
        }
    }
}

impl BytecodeChunk {
    /// The source `(line, column)` of the instruction at `pc`.
    pub fn position_at(&self, pc: usize) -> Option<(u32, u32)> {
        self.positions.iter().take_while(|(start, _, _)| *start as usize <= pc).last().map(|(_, line, column)| (line, column))
    }
}

#[derive(Debug, Clone)]
pub enum ConstEntry {
    Bool(bool),
    Int(i64),
    Float(f64),
    BigInt(JsStr),
    String(JsStr),
    Null,
    Undefined,
    Function(usize),
    DynamicFunction(usize),
    /// A function made with this code, on its own.
    Code(std::rc::Rc<BytecodeChunk>),
    Global(JsStr),
    Uninit,
}

// A large script has a million of them.
const _: () = assert!(std::mem::size_of::<ConstEntry>() == 16);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Opcode {
    PushConst = 0x01,
    Pop = 0x02,
    PushConst16 = 0x0F,
    Dup = 0x06,
    Swap = 0x07,
    LoadLocal = 0x03,
    StoreLocal = 0x04,
    LoadLocal16 = 0x08,
    StoreLocal16 = 0x09,
    LoadThis = 0x05,
    Add = 0x10,
    Sub = 0x11,
    Mul = 0x12,
    Div = 0x13,
    Mod = 0x15,
    Pow = 0x16,
    Lt = 0x14,
    Lte = 0x19,
    Gt = 0x1a,
    Gte = 0x1b,
    StrictEq = 0x17,
    StrictNotEq = 0x1c,
    Eq = 0x2a,
    NotEq = 0x2b,
    In = 0x2c,
    LeftShift = 0x1e,
    RightShift = 0x1f,
    UnsignedRightShift = 0x23,
    BitwiseAnd = 0x24,
    BitwiseOr = 0x25,
    BitwiseXor = 0x26,
    Not = 0x18,
    BitwiseNot = 0x27,
    Instanceof = 0x28,
    Typeof = 0x1d,
    Delete = 0x29,
    NewObject = 0x50,
    NewObjectWithProto = 0x56,
    NewArray = 0x51,
    /// Pops a value and adds it to the array below it, which stays.
    Append = 0x5a,
    /// How many operands it takes, and how many elements will come (16 bits).
    ArrayOf = 0x5c,
    /// Pop an iterator; push its next value and whether it gave one without its `next`. Without a
    /// value, `true` takes the place of it when the iterator has nothing left.
    StepIterator = 0x5b,
    GetProp = 0x52,
    SetProp = 0x53,
    GetPropDyn = 0x54,
    SetPropDyn = 0x55,
    GetProp16 = 0x57,
    SetProp16 = 0x58,
    Call = 0x40,
    CallBuiltin = 0x41,
    CallBuiltin16 = 0x45,
    /// The next `SetProp`/`SetPropDyn` defines its property (class members).
    DefineNext = 0x3d,
    /// Pushes the running function value (see `HirOp::LoadCallee`).
    LoadCallee = 0x3c,
    CallMethod = 0x42,
    New = 0x43,
    NewMethod = 0x44,
    Throw = 0x21,
    Rethrow = 0x22,
    /// `Rethrow` with a u16 slot, for slots past 255.
    Rethrow16 = 0x3a,
    /// u16 slot: closures keep the slot's old binding.
    RenewBinding = 0x2d,
    JumpIfFalse = 0x30,
    /// `JumpIfFalse`, `Jump` and `JumpIfNullish` with 32-bit offsets, used
    /// throughout a function whose code is too long for 16-bit ones.
    JumpIfFalseWide = 0x64,
    JumpWide = 0x65,
    JumpIfNullishWide = 0x66,
    JumpIfNullish = 0x32,
    Jump = 0x31,
    Return = 0x20,
    Yield = 0x60,
    /// Makes the next `Yield` pass its operand, an iterator result, on as it is.
    YieldResult = 0x61,
    MakeGenerator = 0x62,
    Await = 0x63,
    /// Rebinds `this` to the result of a `super(...)` call.
    BindSuperThis = 0x46,
    /// Constant index as a 32-bit operand, for pools past 65535 entries.
    PushConst32 = 0x47,
    GetProp32 = 0x48,
    /// Converts the key on top of the stack, above its base, to a property key once.
    ToPropertyKey = 0x59,
    SetProp32 = 0x49,
    /// Pushes the global object, or throws a ReferenceError when it lacks the named
    /// property. Always followed by a `GetProp` of the same name.
    CheckGlobal = 0x4A,
    CheckGlobal16 = 0x4B,
    CheckGlobal32 = 0x4C,
    /// Pushes the `new.target` of the running frame.
    LoadNewTarget = 0x67,
    /// Pops a value that the next call made by `super(...)` passes on as `new.target`.
    SetPendingNewTarget = 0x68,
    ToNumeric = 0x69,
    Increment = 0x6a,
    Decrement = 0x6b,
    /// `Add` for template parts: the right side converts with the string hint.
    Concat = 0x6c,
    Negate = 0x6d,
    UnaryPlus = 0x6e,
    /// Pushes whether the generator was resumed by `return` (not `next`),
    /// right after a `yield`.
    ResumeIsReturn = 0x6f,
    /// Throws a ReferenceError when the value on top is a binding that was not initialized yet.
    CheckInit = 0x70,
    /// A global binding's holder (see `HirOp::GlobalTarget`): a 32-bit name constant and a mode byte.
    GlobalTarget = 0x71,
    /// Initializes a global lexical binding: a 32-bit name constant.
    InitGlobal = 0x72,
    /// An object of the operands on top: how many, and the 32-bit place of the first one's name
    /// among the constants, where the others' follow.
    ObjectOf = 0x73,
    /// Pops a class and pushes where `super.name` in its instance members looks.
    SuperBase = 0x74,
    /// Pops a class and pushes where `super.name` in its static members looks.
    SuperBaseStatic = 0x75,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_are_kept_exactly() {
        let given = vec![(0, 1, 1), (2, 1, 80), (3, 1, 9), (300, 4_000_000, 3), (301, 2, u32::MAX), (u32::MAX, u32::MAX, 0)];
        assert_eq!(Positions::from(given.clone()).iter().collect::<Vec<_>>(), given);
        assert_eq!(Positions::default().iter().next(), None);
    }

    #[test]
    fn bytecode_chunk_creation() {
        let chunk = BytecodeChunk {
            code: Box::new([Opcode::PushConst as u8, 0, Opcode::Return as u8]),
            constants: Box::new([ConstEntry::Int(42)]),
            num_locals: 0,
            param_slots: 0,
            ..Default::default()
        };
        assert_eq!(chunk.constants.len(), 1);
    }
}

impl BytecodeChunk {
    /// The name a function's own source text gives it (`function f(`, `async function f(`
    /// or a method's `f(`); anonymous and arrow functions have none.
    pub fn declared_name(&self) -> Option<String> {
        if let Some(name) = &self.given_name {
            return Some(name.to_string());
        }
        let text = self.source_span.as_ref()?.function_text()?.trim_start();
        let text = text.strip_prefix("async ").unwrap_or(text).trim_start();
        let text = if text.starts_with("function") { text } else { text.trim_start_matches('*').trim_start() };
        let text = match text.strip_prefix("function") {
            Some(rest) => rest.trim_start().trim_start_matches('*').trim_start(),
            None => match text.strip_prefix("class") {
                Some(rest) if rest.starts_with(char::is_whitespace) => rest.trim_start(),
                // A method's name has its parameters after it; `x => ...` has none.
                _ if text.trim_start_matches(|c: char| c.is_alphanumeric() || matches!(c, '_' | '$' | '#')).trim_start().starts_with('(') && !text.starts_with("async(") => text,
                _ => return None,
            },
        };
        let name: String = text.chars().enumerate().take_while(|(i, c)| (*i == 0 && *c == '#') || c.is_alphanumeric() || *c == '_' || *c == '$').map(|(_, c)| c).collect();
        (!name.is_empty() && name != "extends" && !name.starts_with(|c: char| c.is_ascii_digit())).then_some(name)
    }
}
