//! `LIORA_PROFILE`: counts property lookups by path and samples the running
//! function every few thousand instructions. Every two seconds the top
//! functions and the counters go to stderr. Off unless the variable is set.

use std::cell::{Cell, RefCell};
use crate::fast_hash::HashMap;
use std::time::Instant;

/// Property read paths counted by [`bump`].
#[derive(Clone, Copy)]
pub enum Counter {
    /// A read answered by the per-site property cache.
    CacheHit,
    /// A read that went to the heap (cache miss).
    CacheMiss,
    /// A heap read answered by the object's own property.
    Own,
    /// A heap read answered further up the prototype chain.
    ProtoWalk,
    /// A read that found no property.
    Absent,
    /// A read that called a getter.
    Accessor,
    /// A read on a proxy.
    Proxy,
}

const NAMES: [&str; 7] = ["cache_hit", "cache_miss", "own", "proto_walk", "absent", "accessor", "proxy"];

/// Instructions between samples.
const SAMPLE_EVERY: u64 = 4096;

thread_local! {
    static COUNTS: [Cell<u64>; 7] = const { [const { Cell::new(0) }; 7] };
    static SAMPLES: RefCell<HashMap<String, u64>> = RefCell::new(HashMap::default());
    static TICKS: Cell<u64> = const { Cell::new(0) };
    static LAST_DUMP: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Whether profiling is on (`LIORA_PROFILE` is set).
pub fn enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("LIORA_PROFILE").is_some())
}

/// Counts one property read on `counter`.
#[inline]
pub fn bump(counter: Counter) {
    if enabled() {
        COUNTS.with(|counts| {
            let slot = &counts[counter as usize];
            slot.set(slot.get() + 1);
        });
    }
}

/// Every [`SAMPLE_EVERY`] instructions, records the function `describe` names, and
/// dumps the report when two seconds have passed since the last one.
#[inline]
pub fn sample(describe: impl FnOnce() -> String) {
    if !enabled() {
        return;
    }
    let ticks = TICKS.with(|t| {
        let n = t.get().wrapping_add(1);
        t.set(n);
        n
    });
    if ticks % SAMPLE_EVERY != 0 {
        return;
    }
    SAMPLES.with(|s| *s.borrow_mut().entry(describe()).or_insert(0) += 1);
    let now = Instant::now();
    let due = LAST_DUMP.with(|l| match l.get() {
        Some(last) if now.duration_since(last).as_secs_f64() < 2.0 => false,
        _ => {
            l.set(Some(now));
            true
        }
    });
    if due {
        dump();
    }
}

/// Prints the counters and the top 10 sampled functions to stderr.
pub fn dump() {
    let counts: Vec<String> = COUNTS.with(|counts| {
        NAMES.iter().enumerate().map(|(i, name)| format!("{name}={}", counts[i].get())).collect()
    });
    let mut top: Vec<(String, u64)> = SAMPLES.with(|s| s.borrow().iter().map(|(k, v)| (k.clone(), *v)).collect());
    top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let total: u64 = top.iter().map(|(_, n)| n).sum();
    eprintln!("[profile] lookups: {} string_bytes_copied={}", counts.join(" "), string_bytes());
    let ops: Vec<String> = top_opcodes(10).iter().map(|(n, c)| format!("{n}={c}")).collect();
    eprintln!("[profile] opcodes: {}", ops.join(" "));
    for (name, calls, ms) in top_builtins(8) {
        eprintln!("[profile]   builtin {ms:>9.1} ms {calls:>8} calls {name}");
    }
    eprintln!("[profile] samples={total} top:");
    for (name, n) in top.iter().take(10) {
        eprintln!("[profile]   {n:>7} {name}");
    }
}

thread_local! {
    static BUILTIN_TIME: RefCell<HashMap<String, (u64, u128)>> = RefCell::new(HashMap::default());
}

/// Adds one builtin call of `name` that took `nanos`.
pub fn builtin_time(name: &str, nanos: u128) {
    let name = format!("{} <- {name}", caller_name());
    BUILTIN_TIME.with(|t| {
        let mut t = t.borrow_mut();
        let entry = t.entry(name.to_string()).or_insert((0, 0));
        entry.0 += 1;
        entry.1 += nanos;
    });
}

/// The builtins with the most time, as `(name, calls, milliseconds)`.
pub fn top_builtins(count: usize) -> Vec<(String, u64, f64)> {
    let mut rows: Vec<(String, u64, f64)> = BUILTIN_TIME.with(|t| {
        t.borrow().iter().map(|(name, (calls, nanos))| (name.clone(), *calls, *nanos as f64 / 1e6)).collect()
    });
    rows.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
    rows.truncate(count);
    rows
}

thread_local! {
    static CURRENT_CHUNK: Cell<usize> = const { Cell::new(0) };
    static CHUNK_NAMES: RefCell<HashMap<usize, String>> = RefCell::new(HashMap::default());
}

/// Notes the function now running, so builtin time can name its caller.
#[inline]
pub fn note_chunk(chunk: usize, describe: impl FnOnce() -> String) {
    if !enabled() {
        return;
    }
    CURRENT_CHUNK.with(|c| c.set(chunk));
    CHUNK_NAMES.with(|names| {
        names.borrow_mut().entry(chunk).or_insert_with(describe);
    });
}

fn caller_name() -> String {
    let chunk = CURRENT_CHUNK.with(|c| c.get());
    CHUNK_NAMES.with(|names| names.borrow().get(&chunk).cloned().unwrap_or_else(|| "?".to_string()))
}

thread_local! {
    static OPCODES: RefCell<Vec<u64>> = RefCell::new(vec![0; 256]);
}

/// Counts one executed instruction of opcode `op`.
#[inline]
pub fn count_opcode(op: u8) {
    if enabled() {
        OPCODES.with(|o| o.borrow_mut()[op as usize] += 1);
    }
}

/// The opcodes executed most, as `(name, count)`.
pub fn top_opcodes(count: usize) -> Vec<(&'static str, u64)> {
    let mut rows: Vec<(&'static str, u64)> = OPCODES.with(|o| {
        o.borrow()
            .iter()
            .enumerate()
            .filter(|(_, n)| **n > 0)
            .map(|(op, n)| (crate::ir::disasm::opcode_name(op as u8), *n))
            .collect()
    });
    rows.sort_by(|a, b| b.1.cmp(&a.1));
    rows.truncate(count);
    rows
}

thread_local! {
    static STRING_BYTES: Cell<u64> = const { Cell::new(0) };
}

/// Counts `bytes` of string text copied by a value clone.
#[inline]
pub fn copy_string(value: &crate::runtime::Value) {
    if enabled()
        && let crate::runtime::Value::String(text) = value
    {
        STRING_BYTES.with(|b| b.set(b.get() + text.len() as u64));
    }
}

/// The string bytes copied so far.
pub fn string_bytes() -> u64 {
    STRING_BYTES.with(|b| b.get())
}
