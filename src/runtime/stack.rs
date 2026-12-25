//! How much of the thread's native stack is left. What calls itself for nested source or values
//! asks here, so hostile nesting becomes an error and not a crash.

/// Asked each time: a thread may run on more than one stack, as an embedder can switch to a larger
/// one, and the next can lie where an earlier one was.
#[cfg(windows)]
#[inline]
fn bounds() -> (usize, usize) {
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
fn bounds() -> (usize, usize) {
    thread_local!(static ENDS: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) });
    let known = ENDS.get();
    if (known.0..known.1).contains(&here()) {
        return known;
    }
    let high = here();
    ENDS.set((high.saturating_sub(1 << 20), high));
    ENDS.get()
}

#[inline(always)]
fn here() -> usize {
    let mark = 0u8;
    std::ptr::from_ref(std::hint::black_box(&mark)) as usize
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
