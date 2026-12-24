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
    pub code: Vec<u8>,
    pub constants: Vec<ConstEntry>,
    pub num_locals: u32,
    /// The local variables and their slots, sorted by name.
    pub named_locals: Vec<(String, u32)>,
    pub mapped_arguments_slots: Vec<Option<u32>>,
    pub captured_names: Vec<String>,
    pub rest_param_index: Option<u32>,
    /// The first locals, which take the arguments; further arguments have no local.
    pub param_slots: u32,
    pub handlers: Vec<ExceptionHandler>,
    pub arguments_slot: Option<u32>,
    pub is_generator: bool,
    pub is_async: bool,
    /// An arrow function or a method: it cannot be constructed.
    pub no_construct: bool,
    /// Source positions: `(pc, line, column)` where an instruction from a
    /// new source location starts, ascending by `pc`.
    pub positions: Vec<(u32, u32, u32)>,
    /// For each direct `eval` call (by pc): the block-scoped bindings
    /// visible there, as (source name, slot name).
    pub eval_scopes: Vec<(u32, Vec<(String, String)>)>,
    /// For each call instruction (by pc): its callee's source text, for errors.
    pub callee_names: Vec<(u32, String)>,
    /// Strict mode code: failed assignments and deletions throw.
    pub is_strict: bool,
    /// Byte range of the function in its source text, for `toString`.
    pub source_span: Option<FunctionSource>,
    /// The function's `name` when it is not the one its own text shows.
    pub given_name: Option<std::rc::Rc<str>>,
    /// The function's `length`.
    pub length: u32,
    /// Where each captured variable is in the enclosing function's locals and
    /// in this one's, worked out when the first closure is made.
    pub capture_slots: OnceCell<Vec<(Option<u32>, u32)>>,
    /// Its machine code, once it runs often.
    pub native: crate::vm::native::Native,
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
            self.captured_names.iter().filter_map(|name| Some((outer.slot_named(name), self.slot_named(name)?))).collect()
        })
    }

    /// The slot of the local variable `name`.
    pub fn slot_named(&self, name: &str) -> Option<u32> {
        let at = self.named_locals.binary_search_by(|(local, _)| local.as_str().cmp(name)).ok()?;
        Some(self.named_locals[at].1)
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
        let index = self.positions.partition_point(|(start, _, _)| (*start as usize) <= pc);
        index.checked_sub(1).map(|i| (self.positions[i].1, self.positions[i].2))
    }
}

#[derive(Debug, Clone)]
pub enum ConstEntry {
    Bool(bool),
    Int(i64),
    Float(f64),
    BigInt(String),
    String(crate::runtime::JsStr),
    Null,
    Undefined,
    Function(usize),
    DynamicFunction(usize),
    Global(crate::runtime::JsStr),
}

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
    YieldDelegate = 0x61,
    MakeGenerator = 0x62,
    Await = 0x63,
    /// Rebinds `this` to the result of a `super(...)` call.
    BindSuperThis = 0x46,
    /// Constant index as a 32-bit operand, for pools past 65535 entries.
    PushConst32 = 0x47,
    GetProp32 = 0x48,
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytecode_chunk_creation() {
        let chunk = BytecodeChunk {
            code: vec![Opcode::PushConst as u8, 0, Opcode::Return as u8],
            constants: vec![ConstEntry::Int(42)],
            num_locals: 0,
            named_locals: vec![],
            mapped_arguments_slots: vec![],
            captured_names: vec![],
            rest_param_index: None,
            param_slots: 0,
            handlers: vec![],
            arguments_slot: None,
            is_generator: false,
            is_async: false,
            no_construct: false,
            positions: Vec::new(),
            eval_scopes: Vec::new(),
            capture_slots: Default::default(),
            native: Default::default(),
            callee_names: Vec::new(),
            is_strict: false,
            source_span: None,
            given_name: None,
            length: 0,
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
