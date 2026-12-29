//! Memory of a `SharedArrayBuffer`, which several heaps on several threads hold at once.
//!
//! The bytes are reached only through atomic operations: relaxed for plain element accesses and
//! `SeqCst` for `Atomics`, so no access is a data race. The block is allocated at its largest
//! size, so growing never moves it.

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering};

pub struct SharedBlock {
    memory: NonNull<u8>,
    layout: Layout,
    capacity: usize,
    len: AtomicUsize,
}

// SAFETY: the memory is reached only through atomics, and the block owns it until dropped.
unsafe impl Send for SharedBlock {}
// SAFETY: as above, no access to the memory is non-atomic.
unsafe impl Sync for SharedBlock {}

impl std::fmt::Debug for SharedBlock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SharedBlock({}/{})", self.len(), self.capacity)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Add,
    And,
    Exchange,
    Or,
    Sub,
    Xor,
}

enum Cell<'a> {
    Byte(&'a AtomicU8),
    Half(&'a AtomicU16),
    Word(&'a AtomicU32),
    Double(&'a AtomicU64),
}

macro_rules! each {
    ($cell:expr, |$atom:ident| $body:expr) => {
        match $cell {
            Cell::Byte($atom) => u64::from($body as u8),
            Cell::Half($atom) => u64::from($body as u16),
            Cell::Word($atom) => u64::from($body as u32),
            Cell::Double($atom) => $body,
        }
    };
}

impl Cell<'_> {
    fn load(&self, order: Ordering) -> u64 {
        each!(self, |atom| atom.load(order))
    }

    fn store(&self, value: u64, order: Ordering) {
        match self {
            Cell::Byte(atom) => atom.store(value as u8, order),
            Cell::Half(atom) => atom.store(value as u16, order),
            Cell::Word(atom) => atom.store(value as u32, order),
            Cell::Double(atom) => atom.store(value, order),
        }
    }

    fn apply(&self, op: Op, value: u64) -> u64 {
        let order = Ordering::SeqCst;
        match op {
            Op::Add => each!(self, |atom| atom.fetch_add(value as _, order)),
            Op::And => each!(self, |atom| atom.fetch_and(value as _, order)),
            Op::Exchange => each!(self, |atom| atom.swap(value as _, order)),
            Op::Or => each!(self, |atom| atom.fetch_or(value as _, order)),
            Op::Sub => each!(self, |atom| atom.fetch_sub(value as _, order)),
            Op::Xor => each!(self, |atom| atom.fetch_xor(value as _, order)),
        }
    }

    fn compare_exchange(&self, expected: u64, replacement: u64) -> u64 {
        let order = Ordering::SeqCst;
        match self {
            Cell::Byte(atom) => u64::from(atom.compare_exchange(expected as u8, replacement as u8, order, order).unwrap_or_else(|old| old)),
            Cell::Half(atom) => u64::from(atom.compare_exchange(expected as u16, replacement as u16, order, order).unwrap_or_else(|old| old)),
            Cell::Word(atom) => u64::from(atom.compare_exchange(expected as u32, replacement as u32, order, order).unwrap_or_else(|old| old)),
            Cell::Double(atom) => atom.compare_exchange(expected, replacement, order, order).unwrap_or_else(|old| old),
        }
    }
}

impl SharedBlock {
    /// A block of `len` zero bytes that can grow to `capacity`, or `None` when memory is refused.
    pub fn new(len: usize, capacity: usize) -> Option<Arc<SharedBlock>> {
        let capacity = capacity.max(len);
        let layout = Layout::from_size_align(capacity.max(1).next_multiple_of(8), 8).ok()?;
        // SAFETY: the layout has a non-zero size.
        let memory = NonNull::new(unsafe { alloc_zeroed(layout) })?;
        Some(Arc::new(SharedBlock { memory, layout, capacity, len: AtomicUsize::new(len) }))
    }

    pub fn len(&self) -> usize {
        self.len.load(Ordering::SeqCst)
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Makes the block `new_len` bytes long; it never shrinks, and never passes its capacity.
    pub fn grow(&self, new_len: usize) -> bool {
        if new_len > self.capacity {
            return false;
        }
        let mut current = self.len.load(Ordering::SeqCst);
        while new_len >= current {
            match self.len.compare_exchange(current, new_len, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return true,
                Err(seen) => current = seen,
            }
        }
        false
    }

    fn cell(&self, at: usize, size: usize) -> Cell<'_> {
        assert!(matches!(size, 1 | 2 | 4 | 8) && at % size == 0 && at + size <= self.capacity, "atomic access out of the block");
        // SAFETY: the assertion keeps `at..at + size` inside the allocation and `at` aligned to the
        // size; the block is 8-aligned, and lives as long as the returned reference to it.
        unsafe {
            let ptr = self.memory.as_ptr().add(at);
            match size {
                1 => Cell::Byte(AtomicU8::from_ptr(ptr)),
                2 => Cell::Half(AtomicU16::from_ptr(ptr.cast())),
                4 => Cell::Word(AtomicU32::from_ptr(ptr.cast())),
                _ => Cell::Double(AtomicU64::from_ptr(ptr.cast())),
            }
        }
    }

    pub fn load(&self, at: usize, size: usize, order: Ordering) -> u64 {
        self.cell(at, size).load(order)
    }

    pub fn store(&self, at: usize, size: usize, value: u64, order: Ordering) {
        self.cell(at, size).store(value, order);
    }

    /// Applies `op` to the element at `at` and gives what it held before.
    pub fn apply(&self, at: usize, size: usize, op: Op, value: u64) -> u64 {
        self.cell(at, size).apply(op, value)
    }

    /// Gives what the element held; it is replaced only when that was `expected`.
    pub fn compare_exchange(&self, at: usize, size: usize, expected: u64, replacement: u64) -> u64 {
        self.cell(at, size).compare_exchange(expected, replacement)
    }

    pub fn read(&self, at: usize, count: usize) -> Vec<u8> {
        (at..(at + count).min(self.capacity)).map(|i| self.cell(i, 1).load(Ordering::Relaxed) as u8).collect()
    }

    pub fn write(&self, at: usize, bytes: &[u8]) {
        for (i, byte) in bytes.iter().enumerate().take(self.capacity.saturating_sub(at)) {
            self.cell(at + i, 1).store(u64::from(*byte), Ordering::Relaxed);
        }
    }

    /// An identity for the memory, the same on every thread.
    pub fn address(&self) -> usize {
        self.memory.as_ptr() as usize
    }
}

impl Drop for SharedBlock {
    fn drop(&mut self) {
        // SAFETY: the memory came from `alloc_zeroed` with this layout and is freed once.
        unsafe { dealloc(self.memory.as_ptr(), self.layout) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elements_of_every_size_are_read_back() {
        let block = SharedBlock::new(16, 16).expect("block");
        block.store(8, 4, 0xdead_beef, Ordering::SeqCst);
        assert_eq!(block.load(8, 4, Ordering::SeqCst), 0xdead_beef);
        assert_eq!(block.read(8, 4), [0xef, 0xbe, 0xad, 0xde]);
        assert_eq!(block.apply(8, 4, Op::Add, 1), 0xdead_beef);
        assert_eq!(block.compare_exchange(8, 4, 0xdead_bef0, 5), 0xdead_bef0);
        assert_eq!(block.load(8, 4, Ordering::SeqCst), 5);
        assert_eq!(block.apply(0, 1, Op::Sub, 1), 0);
        assert_eq!(block.load(0, 1, Ordering::SeqCst), 255);
    }

    #[test]
    fn a_block_grows_within_its_capacity_and_never_shrinks() {
        let block = SharedBlock::new(4, 16).expect("block");
        assert!(block.grow(8));
        assert!(!block.grow(4));
        assert!(!block.grow(17));
        assert_eq!(block.len(), 8);
    }

    #[test]
    fn threads_add_without_losing_updates() {
        let block = SharedBlock::new(8, 8).expect("block");
        let workers: Vec<_> = (0..4)
            .map(|_| {
                let block = Arc::clone(&block);
                std::thread::spawn(move || {
                    for _ in 0..1000 {
                        block.apply(0, 4, Op::Add, 1);
                    }
                })
            })
            .collect();
        workers.into_iter().for_each(|worker| worker.join().expect("worker"));
        assert_eq!(block.load(0, 4, Ordering::SeqCst), 4000);
    }
}
