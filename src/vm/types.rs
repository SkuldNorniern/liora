use crate::ir::bytecode::BytecodeChunk;
use crate::runtime::Value;

pub(crate) enum BuiltinResult {
    Push(Value),
    Throw(Value),
    Invoke {
        callee: Value,
        this_arg: Value,
        args: Vec<Value>,
        new_object: Option<usize>,
    },
    ResumeGenerator {
        gen_id: usize,
        sent_value: Value,
        throwing: bool,
    },
}

#[derive(Debug, Clone)]
pub enum Completion {
    Normal(Value),
    Return(Value),
    Throw(Value),
}

#[derive(Debug)]
pub enum VmError {
    StackUnderflow {
        chunk_index: usize,
        pc: usize,
        opcode: u8,
        stack_len: usize,
    },
    InvalidOpcode(u8),
    InvalidConstIndex(usize),
    InvalidJumpTarget {
        pc: usize,
        offset: i16,
    },
    StepLimitExceeded,
    InfiniteLoopDetected,
    Cancelled,
    /// The heap grew past the host's limit (there is no collector yet).
    OutOfMemory,
}

impl std::fmt::Display for VmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StackUnderflow {
                chunk_index,
                pc,
                opcode,
                stack_len,
            } => {
                write!(
                    f,
                    "stack underflow at chunk={} pc={} op=0x{:02x} stack_len={}",
                    chunk_index, pc, opcode, stack_len
                )
            }
            Self::InvalidOpcode(b) => write!(f, "invalid opcode: 0x{:02x}", b),
            Self::InvalidConstIndex(i) => write!(f, "invalid constant index: {}", i),
            Self::InvalidJumpTarget { pc, offset } => {
                write!(
                    f,
                    "invalid jump target from pc={} with offset={}",
                    pc, offset
                )
            }
            Self::StepLimitExceeded => write!(f, "instruction limit exceeded"),
            Self::InfiniteLoopDetected => write!(f, "infinite loop detected"),
            Self::Cancelled => write!(f, "execution cancelled (timeout)"),
            Self::OutOfMemory => write!(f, "heap limit exceeded"),
        }
    }
}

impl std::error::Error for VmError {}

#[derive(Debug, Clone)]
pub struct Program {
    pub chunks: std::rc::Rc<super::chunk_table::ChunkTable>,
    pub entry: usize,
    pub init_entry: Option<usize>,
    pub global_funcs: Vec<(String, usize)>,
    /// One shared chunk per function of this program, so closures made from a
    /// function share its code while each evaluation gets its own function value.
    pub shared_chunks: std::cell::RefCell<std::collections::HashMap<usize, std::rc::Rc<BytecodeChunk>>>,
}

impl Program {
    pub fn shared_chunk(&self, index: usize) -> std::rc::Rc<BytecodeChunk> {
        self.shared_chunks
            .borrow_mut()
            .entry(index)
            .or_insert_with(|| std::rc::Rc::new(self.chunks.get(index).expect("function index").clone()))
            .clone()
    }
}

impl Program {
    /// The shared chunk for `index` when it is one of this program's functions;
    /// otherwise (a function from an eval or constructor table) a copy of `chunk`.
    pub fn shared_chunk_or_copy(&self, index: usize, chunk: &BytecodeChunk) -> std::rc::Rc<BytecodeChunk> {
        if index < self.chunks.len() {
            self.shared_chunk(index)
        } else {
            std::rc::Rc::new(chunk.clone())
        }
    }
}
