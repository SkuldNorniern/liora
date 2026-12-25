//! How much of the thread's native stack is left. What calls itself for nested source or values
//! asks here, so hostile nesting becomes an error and not a crash.

use std::cell::Cell;

thread_local!(static ENDS: Cell<(usize, usize)> = const { Cell::new((0, 0)) });

#[cfg(windows)]
fn ends() -> (usize, usize) {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadStackLimits(low: *mut usize, high: *mut usize);
    }
    let (mut low, mut high) = (0, 0);
    // SAFETY: writes two addresses, for the thread that calls it.
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    (low, high)
}

/// Elsewhere the least a thread gets is taken to start at the first call.
#[cfg(not(windows))]
fn ends() -> (usize, usize) {
    let high = here();
    (high.saturating_sub(1 << 20), high)
}

#[inline(always)]
fn here() -> usize {
    let mark = 0u8;
    std::ptr::from_ref(std::hint::black_box(&mark)) as usize
}

#[inline]
fn bounds() -> (usize, usize) {
    let known = ENDS.get();
    // A thread may run on more than one stack: an embedder can switch to a larger one.
    if (known.0..known.1).contains(&here()) {
        return known;
    }
    let found = ends();
    ENDS.set(found);
    found
}

/// The bytes of the whole stack.
pub fn size() -> usize {
    let (low, high) = bounds();
    high - low
}

/// Whether so little is left that a walk must not go deeper: an eighth, or 4 MB of a large one.
/// The rest is for what the last level still calls.
#[inline]
pub fn is_low() -> bool {
    let (low, high) = bounds();
    here().saturating_sub(low) < ((high - low) / 8).min(4 << 20)
}
