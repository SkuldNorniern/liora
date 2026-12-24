use super::Value;
use crate::ir::bytecode::BytecodeChunk;

#[derive(Debug, Clone, PartialEq)]
pub enum GeneratorStatus {
    NotStarted,
    Suspended,
    Completed,
}

#[derive(Debug, Clone, Default)]
pub enum PromiseState {
    #[default]
    Pending,
    Fulfilled(Value),
    Rejected(Value),
}

/// A promise: its state, the reactions waiting on it, whether its
/// resolution has begun (resolving functions work once), and whether
/// anything ever handled it.
#[derive(Debug, Clone, Default)]
pub struct PromiseRecord {
    pub state: PromiseState,
    pub fulfill_reactions: Vec<Reaction>,
    pub reject_reactions: Vec<Reaction>,
    pub resolved: bool,
    pub handled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReactionKind {
    Fulfill,
    Reject,
}

/// What happens when a promise settles: call `handler` and settle
/// `capability` with its outcome, or resume an `await`ing async function.
#[derive(Debug, Clone)]
pub struct Reaction {
    pub kind: ReactionKind,
    pub handler: Value,
    pub capability: Option<usize>,
    /// The suspended async function to resume, by generator state id.
    pub resume: Option<usize>,
}

/// A queued promise job (a microtask).
#[derive(Debug, Clone)]
pub enum Job {
    Reaction { reaction: Reaction, argument: Value },
    /// Adopt a thenable's state: call `then` on it with `promise`'s
    /// resolving functions.
    ResolveThenable { promise: usize, thenable: Value, then: Value },
    /// A callback the host queued (`queueMicrotask`).
    Callback { callback: Value },
}

#[derive(Debug, Clone)]
pub struct GeneratorState {
    pub chunk: BytecodeChunk,
    pub is_dynamic: bool,
    pub dyn_index: usize,
    pub pc: usize,
    pub locals: Vec<Value>,
    pub operand_stack: Vec<Value>,
    pub status: GeneratorStatus,
    pub this_value: Value,
    /// Closure cells of the suspended frame's variables, by slot; the frame
    /// that resumes it owns them again.
    pub cells: Vec<(u32, usize)>,
    /// For an async function: the promise its completion settles.
    pub async_promise: Option<usize>,
    /// The closure whose captured variables the frame works on.
    pub dynamic_function_id: Option<usize>,
    /// For an async generator: the `next`/`throw`/`return` calls waiting,
    /// oldest first, each with the promise it returned.
    pub async_requests: Option<std::collections::VecDeque<AsyncGenRequest>>,
    /// An async generator is running one of its requests.
    pub busy: bool,
    /// Set when the generator is resumed by `return`: the `yield` it resumes
    /// then returns (running `finally` blocks) instead of continuing.
    pub return_pending: bool,
}

impl GeneratorState {
    /// The state of no generator: what a freed slot holds.
    pub(crate) fn finished() -> Self {
        Self {
            chunk: BytecodeChunk::default(),
            is_dynamic: false,
            dyn_index: 0,
            pc: 0,
            locals: Vec::new(),
            operand_stack: Vec::new(),
            status: GeneratorStatus::Completed,
            this_value: Value::Undefined,
            cells: Vec::new(),
            async_promise: None,
            dynamic_function_id: None,
            async_requests: None,
            busy: false,
            return_pending: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsyncGenKind {
    Next,
    Throw,
    Return,
}

#[derive(Debug, Clone)]
pub struct AsyncGenRequest {
    pub kind: AsyncGenKind,
    pub value: Value,
    pub promise: usize,
}

#[derive(Debug, Clone)]
pub struct DynamicCapture {
    pub name: String,
    pub inner_slot: u32,
    pub outer_slot: Option<u32>,
    pub outer_frame_id: Option<usize>,
    pub value: Value,
    /// The binding cell this capture shares with the defining frame and
    /// every other closure over the same variable.
    pub cell: Option<usize>,
}

/// A promise rejection the host should hear about, in the order it happened.
#[derive(Debug, Clone, PartialEq)]
pub enum RejectionEvent {
    /// A promise was rejected with no handler attached (`unhandledrejection`).
    Unhandled { promise: Value, reason: Value },
    /// A handler was attached to a promise reported as unhandled (`rejectionhandled`).
    Handled { promise: Value },
}
