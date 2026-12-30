use super::Value;
use crate::ir::bytecode::BytecodeChunk;

#[derive(Debug, Clone, PartialEq)]
pub enum GeneratorStatus {
    NotStarted,
    Suspended,
    /// Its frame is on the stack, which holds its locals and operands.
    Running,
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
    /// Read the `then` of a value with the getter or proxy trap found when it was resolved, and
    /// go on from what it gives.
    ReadThen { promise: usize, thenable: Value, callee: Value, args: Vec<Value> },
    /// A callback the host queued (`queueMicrotask`).
    Callback { callback: Value },
}

#[derive(Debug, Clone)]
pub struct GeneratorState {
    pub chunk: std::rc::Rc<BytecodeChunk>,
    pub is_dynamic: bool,
    pub dyn_index: usize,
    pub pc: usize,
    pub locals: Vec<Value>,
    pub operand_stack: Vec<Value>,
    pub status: GeneratorStatus,
    pub this_value: Value,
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
    /// It only binds its parameters so far, for its caller; then it waits for the first `next`.
    pub starting: bool,
    /// A loop runs it and takes its next value as it is, not in a result object.
    pub stepping: bool,
    /// Compiled code left it between two instructions, not at a `yield` that takes a value.
    pub midway: bool,
    /// The result object of a `yield*` a loop asked for, which its `next` gives.
    pub held: Option<Value>,
    /// The generator's prototype: its function's `prototype` when it was made, once that exists.
    pub prototype: Option<usize>,
}

impl GeneratorState {
    /// The state of no generator: what a freed slot holds.
    pub(crate) fn finished() -> Self {
        Self {
            chunk: Default::default(),
            is_dynamic: false,
            dyn_index: 0,
            pc: 0,
            locals: Vec::new(),
            operand_stack: Vec::new(),
            status: GeneratorStatus::Completed,
            this_value: Value::Undefined,
            async_promise: None,
            dynamic_function_id: None,
            async_requests: None,
            busy: false,
            return_pending: false,
            starting: false,
            stepping: false,
            midway: false,
            held: None,
            prototype: None,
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

/// A promise rejection the host should hear about, in the order it happened.
#[derive(Debug, Clone, PartialEq)]
pub enum RejectionEvent {
    /// A promise was rejected with no handler attached (`unhandledrejection`).
    Unhandled { promise: Value, reason: Value },
    /// A handler was attached to a promise reported as unhandled (`rejectionhandled`).
    Handled { promise: Value },
}
