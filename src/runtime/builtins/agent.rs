//! `Atomics.wait`, `notify` and `waitAsync`, and the agents of test262's `$262.agent`.
//!
//! Every agent is a thread with a heap and realm of its own; only the bytes of a
//! `SharedArrayBuffer` are shared. The list of waiters is one for the process, keyed by the
//! memory block and the byte index.

use super::{BuiltinContext, BuiltinError, to_number};
use crate::runtime::heap::buffers::{ElementKind, TypedView};
use crate::runtime::heap::shared::{Op, SharedBlock};
use crate::runtime::state::PromiseState;
use crate::runtime::{Heap, JsStr, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

type Result = std::result::Result<Value, BuiltinError>;

const SLICE: Duration = Duration::from_millis(20);

pub enum Event {
    Woken(u64),
    Message(Message),
}

/// What `broadcast` sends: the memory of a shared buffer, and a number or BigInt.
pub struct Message {
    block: Arc<SharedBlock>,
    max: Option<usize>,
    id: Id,
    ack: Arc<Ack>,
}

enum Id {
    Undefined,
    Number(f64),
    BigInt(String),
}

pub struct Ack {
    pending: Mutex<usize>,
    done: Condvar,
}

#[derive(Default)]
pub struct Inbox {
    events: Mutex<VecDeque<Event>>,
    signal: Condvar,
}

impl Inbox {
    fn push(&self, event: Event) {
        lock(&self.events).push_back(event);
        self.signal.notify_all();
    }

    fn take(&self, wait: Duration) -> Vec<Event> {
        let mut events = lock(&self.events);
        if events.is_empty() && !wait.is_zero() {
            events = self.signal.wait_timeout(events, wait).map(|(events, _)| events).unwrap_or_else(|poisoned| poisoned.into_inner().0);
        }
        events.drain(..).collect()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

enum Wake {
    Thread,
    Inbox(Arc<Inbox>),
}

struct Entry {
    token: u64,
    wake: Wake,
}

#[derive(Default)]
struct Table {
    lists: HashMap<(usize, usize), VecDeque<Entry>>,
    woken: HashSet<u64>,
}

static TABLE: std::sync::LazyLock<Mutex<Table>> = std::sync::LazyLock::new(Mutex::default);
static CHANGED: Condvar = Condvar::new();
static TOKENS: AtomicU64 = AtomicU64::new(1);

struct AsyncWaiter {
    token: u64,
    key: (usize, usize),
    promise: usize,
    deadline: Option<Instant>,
}

/// The agent state of one heap.
pub struct Local {
    inbox: Arc<Inbox>,
    waiters: Vec<AsyncWaiter>,
    messages: VecDeque<Message>,
    can_block: bool,
    hub: Option<Arc<Hub>>,
    owns_hub: bool,
    callback: Option<Value>,
    delivering: Option<(Value, Value)>,
    leaving: bool,
}

impl Local {
    fn new() -> Self {
        Local { inbox: Arc::default(), waiters: Vec::new(), messages: VecDeque::new(), can_block: true, hub: None, owns_hub: false, callback: None, delivering: None, leaving: false }
    }

    pub fn roots(&self) -> impl Iterator<Item = Value> + '_ {
        self.waiters.iter().map(|waiter| Value::Promise(waiter.promise)).chain(self.callback.clone()).chain(self.delivering.iter().flat_map(|(buffer, id)| [buffer.clone(), id.clone()]))
    }
}

impl Drop for Local {
    fn drop(&mut self) {
        let Some(hub) = self.hub.take().filter(|_| self.owns_hub) else { return };
        hub.stop.store(true, Ordering::SeqCst);
        let agents = std::mem::take(&mut *lock(&hub.agents));
        for agent in agents {
            agent.inbox.signal.notify_all();
            let _ = agent.join.join();
        }
    }
}

struct AgentHandle {
    inbox: Arc<Inbox>,
    join: std::thread::JoinHandle<()>,
}

pub struct Hub {
    reports: Mutex<VecDeque<String>>,
    stop: Arc<AtomicBool>,
    agents: Mutex<Vec<AgentHandle>>,
}

impl Heap {
    fn agent_local(&mut self) -> &mut Local {
        self.agent.get_or_insert_with(|| Box::new(Local::new()))
    }

    pub fn set_can_block(&mut self, can_block: bool) {
        self.agent_local().can_block = can_block;
    }

    /// Whether promises of `Atomics.waitAsync` are still waiting to settle here.
    pub fn has_async_waiters(&self) -> bool {
        self.agent.as_ref().is_some_and(|local| !local.waiters.is_empty())
    }

    /// Settles the promises of `waitAsync` whose waiters were notified or timed out, waiting up to
    /// `wait` for one to; gives whether any settled.
    pub fn pump_waiters(&mut self, wait: Duration) -> bool {
        let Some(local) = self.agent.as_mut() else { return false };
        let now = Instant::now();
        let next = local.waiters.iter().filter_map(|waiter| waiter.deadline).min().map(|deadline| deadline.saturating_duration_since(now));
        let wait = next.map_or(wait, |next| next.min(wait));
        let events = local.inbox.take(wait);
        let mut settled = Vec::new();
        for event in events {
            match event {
                Event::Woken(token) => settled.push((token, "ok")),
                Event::Message(message) => local.messages.push_back(message),
            }
        }
        let now = Instant::now();
        let expired: Vec<(u64, (usize, usize))> = local.waiters.iter().filter(|waiter| waiter.deadline.is_some_and(|deadline| deadline <= now)).map(|waiter| (waiter.token, waiter.key)).collect();
        for (token, key) in expired {
            if settled.iter().any(|(woken, _)| *woken == token) {
                continue;
            }
            let mut table = lock(&TABLE);
            let list = table.lists.entry(key).or_default();
            if let Some(at) = list.iter().position(|entry| entry.token == token) {
                list.remove(at);
                settled.push((token, "timed-out"));
            }
        }
        let mut any = false;
        for (token, outcome) in settled {
            let Some(at) = self.agent.as_ref().and_then(|local| local.waiters.iter().position(|waiter| waiter.token == token)) else { continue };
            let waiter = self.agent_local().waiters.remove(at);
            self.resolve_promise(waiter.promise, Value::String(JsStr::from(outcome.to_string())));
            any = true;
        }
        any
    }
}

fn word_of(kind: ElementKind, value: &Value) -> u64 {
    let bits = kind.size() * 8;
    let word = match value {
        Value::BigInt(text) => crate::runtime::bigint::BigInt::parse_radix(text, 10).map(|b| b.to_u64_wrapping()).unwrap_or(0),
        other => {
            let number = to_number(other);
            let whole = number.trunc();
            if !whole.is_finite() {
                0
            } else if whole.abs() < 9.2e18 {
                whole as i64 as u64
            } else {
                whole.rem_euclid(18446744073709551616.0) as u64
            }
        }
    };
    if bits == 64 { word } else { word & ((1u64 << bits) - 1) }
}

fn element(heap: &Heap, args: &[Value]) -> Option<(TypedView, usize)> {
    let Some(Value::Object(id)) = args.first() else { return None };
    let view = heap.typed_view(*id)?;
    let index = args.get(1).map_or(0.0, to_number).max(0.0) as usize;
    Some((view, view.offset + index * view.kind.size()))
}

fn word_value(kind: ElementKind, word: u64) -> Value {
    kind.read(&word.to_le_bytes())
}

fn op_of(code: usize) -> Op {
    [Op::Add, Op::And, Op::Exchange, Op::Or, Op::Sub, Op::Xor][code.min(5)]
}

fn apply_plain(old: u64, op: Op, value: u64) -> u64 {
    match op {
        Op::Add => old.wrapping_add(value),
        Op::And => old & value,
        Op::Exchange => value,
        Op::Or => old | value,
        Op::Sub => old.wrapping_sub(value),
        Op::Xor => old ^ value,
    }
}

fn read_word(heap: &Heap, view: TypedView, at: usize) -> u64 {
    if let Some(block) = heap.shared_block(view.buffer) {
        return block.load(at, view.kind.size(), Ordering::SeqCst);
    }
    let mut word = [0u8; 8];
    if let Some(bytes) = heap.array_buffer_bytes(view.buffer).and_then(|bytes| bytes.get(at..at + view.kind.size()).map(<[u8]>::to_vec)) {
        word[..bytes.len()].copy_from_slice(&bytes);
    }
    u64::from_le_bytes(word)
}

fn write_word(heap: &mut Heap, view: TypedView, at: usize, word: u64) {
    let size = view.kind.size();
    heap.edit_buffer_bytes(view.buffer, at, size, |slot| slot.copy_from_slice(&word.to_le_bytes()[..size]));
}

/// `atomicRmw(array, index, operation, value)`: the element's old value; `operation` counts
/// `add`, `and`, `exchange`, `or`, `sub`, `xor` from 0.
pub fn rmw(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let heap = &mut *ctx.heap;
    let Some((view, at)) = element(heap, args) else { return Ok(Value::Undefined) };
    let op = op_of(args.get(2).map_or(0.0, to_number) as usize);
    let word = word_of(view.kind, args.get(3).unwrap_or(&Value::Undefined));
    let old = match heap.shared_block(view.buffer) {
        Some(block) => block.apply(at, view.kind.size(), op, word),
        None => {
            let old = read_word(heap, view, at);
            write_word(heap, view, at, apply_plain(old, op, word));
            old
        }
    };
    Ok(word_value(view.kind, old))
}

/// `atomicCompareExchange(array, index, expected, replacement)`: the element's old value.
pub fn compare_exchange(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let heap = &mut *ctx.heap;
    let Some((view, at)) = element(heap, args) else { return Ok(Value::Undefined) };
    let expected = word_of(view.kind, args.get(2).unwrap_or(&Value::Undefined));
    let replacement = word_of(view.kind, args.get(3).unwrap_or(&Value::Undefined));
    let old = match heap.shared_block(view.buffer) {
        Some(block) => block.compare_exchange(at, view.kind.size(), expected, replacement),
        None => {
            let old = read_word(heap, view, at);
            if old == expected {
                write_word(heap, view, at, replacement);
            }
            old
        }
    };
    Ok(word_value(view.kind, old))
}

/// `atomicLoad(array, index)`.
pub fn load(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let heap = &*ctx.heap;
    let Some((view, at)) = element(heap, args) else { return Ok(Value::Undefined) };
    Ok(word_value(view.kind, read_word(heap, view, at)))
}

/// `atomicStore(array, index, value)`.
pub fn store(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let heap = &mut *ctx.heap;
    let Some((view, at)) = element(heap, args) else { return Ok(Value::Undefined) };
    let word = word_of(view.kind, args.get(2).unwrap_or(&Value::Undefined));
    match heap.shared_block(view.buffer) {
        Some(block) => block.store(at, view.kind.size(), word, Ordering::SeqCst),
        None => write_word(heap, view, at, word),
    }
    Ok(Value::Undefined)
}

fn throw_type(heap: &mut Heap, message: &str) -> BuiltinError {
    BuiltinError::Throw(super::error::type_error(&[Value::String(JsStr::from(message.to_string()))], heap))
}

fn timeout_of(value: Option<&Value>) -> Option<Duration> {
    let milliseconds = value.map_or(f64::INFINITY, to_number);
    if milliseconds.is_nan() || milliseconds == f64::INFINITY {
        None
    } else {
        Some(Duration::from_secs_f64((milliseconds.max(0.0) / 1000.0).min(31_536_000_000.0)))
    }
}

fn cancelled(heap: &Heap) -> bool {
    heap.interrupt.as_ref().is_some_and(|flag| flag.load(Ordering::Relaxed))
}

/// `atomicWait(array, index, value, timeout)`: `ok`, `not-equal` or `timed-out`.
pub fn wait(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let heap = &mut *ctx.heap;
    let Some((view, at)) = element(heap, args) else { return Ok(Value::Undefined) };
    if !heap.agent_local().can_block {
        return Err(throw_type(heap, "Atomics.wait cannot block in this agent"));
    }
    let Some(block) = heap.shared_block(view.buffer) else { return Err(throw_type(heap, "Atomics.wait requires a shared typed array")) };
    let word = word_of(view.kind, args.get(2).unwrap_or(&Value::Undefined));
    let deadline = timeout_of(args.get(3)).map(|timeout| Instant::now() + timeout);
    let key = (block.address(), at);
    let token = TOKENS.fetch_add(1, Ordering::Relaxed);
    let mut table = lock(&TABLE);
    if block.load(at, view.kind.size(), Ordering::SeqCst) != word {
        return Ok(Value::String(JsStr::from("not-equal".to_string())));
    }
    table.lists.entry(key).or_default().push_back(Entry { token, wake: Wake::Thread });
    let outcome = loop {
        if table.woken.remove(&token) {
            break "ok";
        }
        let now = Instant::now();
        let left = deadline.map(|deadline| deadline.saturating_duration_since(now));
        if left.is_some_and(|left| left.is_zero()) || cancelled(heap) {
            if let Some(list) = table.lists.get_mut(&key) {
                list.retain(|entry| entry.token != token);
            }
            break "timed-out";
        }
        let slice = left.map_or(SLICE, |left| left.min(SLICE));
        table = CHANGED.wait_timeout(table, slice).map(|(table, _)| table).unwrap_or_else(|poisoned| poisoned.into_inner().0);
    };
    Ok(Value::String(JsStr::from(outcome.to_string())))
}

/// `atomicNotify(array, index, count)`: how many waiters it woke.
pub fn notify(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let heap = &mut *ctx.heap;
    let Some((view, at)) = element(heap, args) else { return Ok(Value::Undefined) };
    let Some(block) = heap.shared_block(view.buffer) else { return Ok(Value::Int(0)) };
    let count = args.get(2).map_or(f64::INFINITY, to_number);
    let mut woken = 0usize;
    let mut table = lock(&TABLE);
    let key = (block.address(), at);
    while (woken as f64) < count {
        let Some(entry) = table.lists.get_mut(&key).and_then(VecDeque::pop_front) else { break };
        match entry.wake {
            Wake::Thread => {
                table.woken.insert(entry.token);
            }
            Wake::Inbox(inbox) => inbox.push(Event::Woken(entry.token)),
        }
        woken += 1;
    }
    drop(table);
    CHANGED.notify_all();
    Ok(Value::Int(woken as i32))
}

fn result_object(heap: &mut Heap, is_async: bool, value: Value) -> Value {
    let object = heap.alloc_object();
    heap.set_prop(object, "async", Value::Bool(is_async));
    heap.set_prop(object, "value", value);
    Value::Object(object)
}

/// `atomicWaitAsync(array, index, value, timeout)`: `{ async, value }` as `Atomics.waitAsync` returns.
pub fn wait_async(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let heap = &mut *ctx.heap;
    let Some((view, at)) = element(heap, args) else { return Ok(Value::Undefined) };
    let Some(block) = heap.shared_block(view.buffer) else { return Err(throw_type(heap, "Atomics.waitAsync requires a shared typed array")) };
    let word = word_of(view.kind, args.get(2).unwrap_or(&Value::Undefined));
    let timeout = timeout_of(args.get(3));
    let key = (block.address(), at);
    let mut table = lock(&TABLE);
    if block.load(at, view.kind.size(), Ordering::SeqCst) != word {
        drop(table);
        return Ok(result_object(heap, false, Value::String(JsStr::from("not-equal".to_string()))));
    }
    if timeout.is_some_and(|timeout| timeout.is_zero()) {
        drop(table);
        return Ok(result_object(heap, false, Value::String(JsStr::from("timed-out".to_string()))));
    }
    let token = TOKENS.fetch_add(1, Ordering::Relaxed);
    let inbox = Arc::clone(&heap.agent_local().inbox);
    table.lists.entry(key).or_default().push_back(Entry { token, wake: Wake::Inbox(inbox) });
    drop(table);
    let promise = heap.alloc_promise(PromiseState::Pending);
    let deadline = timeout.map(|timeout| Instant::now() + timeout);
    heap.agent_local().waiters.push(AsyncWaiter { token, key, promise, deadline });
    Ok(result_object(heap, true, Value::Promise(promise)))
}

// The agents of `$262.agent`.

/// Methods of `$262.agent` are called with the agent object as first argument.
fn receiver_dropped(args: &[Value]) -> &[Value] {
    args.get(1..).unwrap_or(&[])
}

fn hub_of(heap: &mut Heap) -> Arc<Hub> {
    let local = heap.agent_local();
    if local.hub.is_none() {
        local.hub = Some(Arc::new(Hub { reports: Mutex::default(), stop: Arc::default(), agents: Mutex::default() }));
        local.owns_hub = true;
    }
    local.hub.clone().expect("a hub was made")
}

fn text_arg(args: &[Value], at: usize) -> String {
    match args.get(at) {
        Some(Value::BigInt(text)) => text.trim_end_matches('n').to_string(),
        Some(value) => value.to_string().to_string(),
        None => String::new(),
    }
}

/// The `agent` object of a realm: the functions of the main agent, or of an agent that was started.
pub fn make_agent_object(heap: &mut Heap, main: bool) -> usize {
    let object = heap.alloc_object();
    let names: &[(&str, &str)] = if main {
        &[("start", "agentStart"), ("broadcast", "agentBroadcast"), ("getReport", "agentGetReport"), ("sleep", "agentSleep"), ("monotonicNow", "agentNow")]
    } else {
        &[("receiveBroadcast", "agentReceive"), ("report", "agentReport"), ("sleep", "agentSleep"), ("leaving", "agentLeaving"), ("monotonicNow", "agentNow"), ("liora_deliver", "agentDeliver")]
    };
    for (key, native) in names {
        if let Some(id) = super::resolve("$262", native) {
            heap.set_prop(object, key, Value::Builtin(id));
        }
    }
    object
}

pub fn agent_start(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let args = receiver_dropped(args);
    let source = text_arg(args, 0);
    let hub = hub_of(ctx.heap);
    let (ready, started) = std::sync::mpsc::channel();
    let inbox = Arc::new(Inbox::default());
    let thread_hub = Arc::clone(&hub);
    let thread_inbox = Arc::clone(&inbox);
    let join = std::thread::Builder::new().stack_size(16 * 1024 * 1024).spawn(move || run_agent(source, thread_hub, thread_inbox, ready));
    match join {
        Ok(join) => {
            lock(&hub.agents).push(AgentHandle { inbox, join });
            let _ = started.recv_timeout(Duration::from_secs(5));
            Ok(Value::Undefined)
        }
        Err(_) => Err(throw_type(ctx.heap, "cannot start an agent")),
    }
}

struct AgentHost;

impl crate::host::HostHooks for AgentHost {
    fn print(&self, _args: &[&str]) {}
}

fn run_agent(source: String, hub: Arc<Hub>, inbox: Arc<Inbox>, ready: std::sync::mpsc::Sender<()>) {
    let host = AgentHost;
    let mut realm = crate::realm::Realm::new();
    realm.enable_test262();
    realm.set_interrupt_flag(Some(Arc::clone(&hub.stop)));
    let heap = realm.heap_mut();
    let agent = make_agent_object(heap, false);
    let global = heap.global_object();
    if let Value::Object(dollar) = heap.get_prop(global, "$262") {
        heap.set_prop(dollar, "agent", Value::Object(agent));
    }
    let local = heap.agent_local();
    local.inbox = inbox;
    local.hub = Some(Arc::clone(&hub));
    let _ = ready.send(());
    let _ = realm.run_script(&host, &source);
    loop {
        let _ = realm.perform_microtask_checkpoint(&host);
        let heap = realm.heap_mut();
        if hub.stop.load(Ordering::SeqCst) || heap.agent_local().leaving {
            break;
        }
        heap.pump_waiters(SLICE);
        while let Some(message) = realm.heap_mut().agent_local().messages.pop_front() {
            deliver(&mut realm, &host, message);
            if realm.heap_mut().agent_local().leaving {
                return;
            }
        }
    }
}

fn deliver(realm: &mut crate::realm::Realm, host: &AgentHost, message: Message) {
    let heap = realm.heap_mut();
    let prototype = match heap.get_global("SharedArrayBuffer") {
        Value::Object(constructor) => heap.get_prop(constructor, "prototype").as_object_id(),
        _ => None,
    };
    let buffer = heap.alloc_shared_over(Arc::clone(&message.block), message.max, prototype);
    let id = match &message.id {
        Id::Undefined => Value::Undefined,
        Id::Number(number) => Value::Number(*number),
        Id::BigInt(text) => Value::BigInt(text.as_str().into()),
    };
    let local = heap.agent_local();
    let has_callback = local.callback.is_some();
    local.delivering = has_callback.then(|| (Value::Object(buffer), id));
    {
        let mut pending = lock(&message.ack.pending);
        *pending = pending.saturating_sub(1);
        message.ack.done.notify_all();
    }
    if has_callback {
        let _ = realm.run_script(host, "$262.agent.liora_deliver();");
        realm.heap_mut().agent_local().delivering = None;
    }
}

/// Called from an agent's script: `$262.agent.liora_deliver()` runs the callback with the message.
pub fn agent_deliver(_args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let local = ctx.heap.agent_local();
    let (Some(callback), Some((buffer, id))) = (local.callback.clone(), local.delivering.clone()) else { return Ok(Value::Undefined) };
    Err(BuiltinError::Invoke { callee: callback, this_arg: Value::Undefined, args: vec![buffer, id], new_object: None })
}

pub fn agent_receive(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let args = receiver_dropped(args);
    ctx.heap.agent_local().callback = args.first().cloned();
    Ok(Value::Undefined)
}

pub fn agent_report(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let args = receiver_dropped(args);
    let text = text_arg(args, 0);
    if let Some(hub) = ctx.heap.agent_local().hub.clone() {
        lock(&hub.reports).push_back(text);
    }
    Ok(Value::Undefined)
}

pub fn agent_leaving(_args: &[Value], ctx: &mut BuiltinContext) -> Result {
    ctx.heap.agent_local().leaving = true;
    Ok(Value::Undefined)
}

pub fn agent_get_report(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let args = receiver_dropped(args);
    let hub = hub_of(ctx.heap);
    let report = lock(&hub.reports).pop_front();
    Ok(report.map_or(Value::Null, |text| Value::String(JsStr::from(text))))
}

pub fn agent_sleep(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let args = receiver_dropped(args);
    let wanted = Duration::from_secs_f64(args.first().map_or(0.0, to_number).clamp(0.0, 600_000.0) / 1000.0);
    let until = Instant::now() + wanted;
    while !cancelled(ctx.heap) {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        std::thread::sleep(left.min(SLICE));
    }
    Ok(Value::Undefined)
}

pub fn agent_now(_args: &[Value], _ctx: &mut BuiltinContext) -> Result {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    Ok(Value::Number(START.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0))
}

pub fn agent_broadcast(args: &[Value], ctx: &mut BuiltinContext) -> Result {
    let args = receiver_dropped(args);
    let heap = &mut *ctx.heap;
    let Some(Value::Object(buffer)) = args.first() else { return Err(throw_type(heap, "broadcast needs a SharedArrayBuffer")) };
    let (Some(block), Some(data)) = (heap.shared_block(*buffer), heap.array_buffer_data(*buffer)) else { return Err(throw_type(heap, "broadcast needs a SharedArrayBuffer")) };
    let max = data.max_length;
    let id = match args.get(1) {
        None | Some(Value::Undefined) => Id::Undefined,
        Some(Value::BigInt(text)) => Id::BigInt(text.to_string()),
        Some(other) => Id::Number(to_number(other)),
    };
    let hub = hub_of(heap);
    let inboxes: Vec<Arc<Inbox>> = lock(&hub.agents).iter().map(|agent| Arc::clone(&agent.inbox)).collect();
    let ack = Arc::new(Ack { pending: Mutex::new(inboxes.len()), done: Condvar::new() });
    for inbox in &inboxes {
        inbox.push(Event::Message(Message { block: Arc::clone(&block), max, id: match &id { Id::Undefined => Id::Undefined, Id::Number(n) => Id::Number(*n), Id::BigInt(t) => Id::BigInt(t.clone()) }, ack: Arc::clone(&ack) }));
    }
    let mut pending = lock(&ack.pending);
    while *pending > 0 && !cancelled(heap) && !hub.stop.load(Ordering::SeqCst) {
        pending = ack.done.wait_timeout(pending, SLICE).map(|(pending, _)| pending).unwrap_or_else(|poisoned| poisoned.into_inner().0);
    }
    Ok(Value::Undefined)
}
