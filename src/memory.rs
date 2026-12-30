//! An allocator for the many small, short-lived blocks a script makes: each thread keeps the
//! freed ones of a size for its next of that size. Large blocks are the system's.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::ptr::null_mut;

const STEP: usize = 16;
const LARGEST: usize = 512;
const KINDS: usize = LARGEST / STEP;
/// What is asked of the system at a time.
const FIRST_CHUNK: usize = 16 << 10;
const LARGEST_CHUNK: usize = 1 << 20;

struct Free {
    next: *mut Free,
}

struct Blocks {
    free: [Cell<*mut Free>; KINDS],
    /// The part of the newest chunk that was never handed out.
    at: Cell<usize>,
    end: Cell<usize>,
    chunk: Cell<usize>,
}

thread_local! {
    // Nothing here is dropped, so that blocks can be freed while a thread ends.
    static BLOCKS: Blocks = const {
        Blocks { free: [const { Cell::new(null_mut()) }; KINDS], at: Cell::new(0), end: Cell::new(0), chunk: Cell::new(FIRST_CHUNK) }
    };
}

/// The place in `Blocks::free` for blocks of this layout, when they are small.
#[inline(always)]
fn kind(layout: Layout) -> Option<usize> {
    (layout.size() <= LARGEST && layout.align() <= STEP && layout.size() != 0).then(|| (layout.size() - 1) / STEP)
}

pub struct SmallBlocks;

impl SmallBlocks {
    #[cold]
    #[inline(never)]
    fn carve(blocks: &Blocks, kind: usize) -> *mut u8 {
        let size = (kind + 1) * STEP;
        if blocks.end.get() - blocks.at.get() < size {
            // What is left of the old chunk goes to the free blocks of its size.
            let left = blocks.end.get() - blocks.at.get();
            if left >= STEP {
                let place = &blocks.free[left / STEP - 1];
                let block = blocks.at.get() as *mut Free;
                // SAFETY: the rest of the chunk is `left` unused bytes.
                unsafe { block.write(Free { next: place.get() }) };
                place.set(block);
            }
            let chunk = blocks.chunk.get();
            // SAFETY: the layout is not empty and its alignment a power of two.
            let start = unsafe { System.alloc(Layout::from_size_align_unchecked(chunk, STEP)) };
            if start.is_null() {
                blocks.at.set(blocks.end.get());
                return start;
            }
            blocks.at.set(start as usize);
            blocks.end.set(start as usize + chunk);
            blocks.chunk.set((chunk * 2).min(LARGEST_CHUNK));
        }
        let block = blocks.at.get();
        blocks.at.set(block + size);
        block as *mut u8
    }
}

// SAFETY: a small block is part of a chunk that is never given back, belongs to one owner until
// it is freed, and is at least as large as its layout; every other call goes to the system.
unsafe impl GlobalAlloc for SmallBlocks {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let Some(kind) = kind(layout) else { return unsafe { System.alloc(layout) } };
        BLOCKS.with(|blocks| {
            let place = &blocks.free[kind];
            let block = place.get();
            if block.is_null() {
                return Self::carve(blocks, kind);
            }
            place.set(unsafe { (*block).next });
            block.cast()
        })
    }

    #[inline]
    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        let Some(kind) = kind(layout) else { return unsafe { System.dealloc(block, layout) } };
        BLOCKS.with(|blocks| {
            let place = &blocks.free[kind];
            let block = block.cast::<Free>();
            unsafe { block.write(Free { next: place.get() }) };
            place.set(block);
        });
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if kind(layout).is_none() {
            return unsafe { System.alloc_zeroed(layout) };
        }
        let block = unsafe { self.alloc(layout) };
        if !block.is_null() {
            unsafe { block.write_bytes(0, layout.size()) };
        }
        block
    }

    #[inline]
    unsafe fn realloc(&self, block: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let wanted = unsafe { Layout::from_size_align_unchecked(size, layout.align()) };
        match (kind(layout), kind(wanted)) {
            (None, None) => unsafe { System.realloc(block, layout, size) },
            (from, to) if from == to => block,
            _ => {
                let new = unsafe { self.alloc(wanted) };
                if !new.is_null() {
                    unsafe {
                        block.copy_to_nonoverlapping(new, layout.size().min(size));
                        self.dealloc(block, layout);
                    }
                }
                new
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_keep_their_bytes_and_come_back() {
        let blocks = SmallBlocks;
        let mut held = Vec::new();
        for round in 0..3u8 {
            for size in 1..700usize {
                let layout = Layout::from_size_align(size, 8).unwrap();
                unsafe {
                    let block = blocks.alloc(layout);
                    assert!(!block.is_null() && block as usize % 8 == 0);
                    block.write_bytes(size as u8 ^ round, size);
                    held.push((block, layout, size as u8 ^ round));
                }
            }
            for (at, (block, layout, byte)) in std::mem::take(&mut held).into_iter().enumerate() {
                let size = (layout.size() * (at % 4) / 2).max(1);
                unsafe {
                    let block = blocks.realloc(block, layout, size);
                    let kept = std::slice::from_raw_parts(block, size.min(layout.size()));
                    assert!(kept.iter().all(|found| *found == byte));
                    blocks.dealloc(block, Layout::from_size_align(size, 8).unwrap());
                }
            }
        }
        let zeroed = Layout::from_size_align(48, 16).unwrap();
        unsafe {
            let block = blocks.alloc_zeroed(zeroed);
            assert!(std::slice::from_raw_parts(block, 48).iter().all(|byte| *byte == 0));
            blocks.dealloc(block, zeroed);
        }
    }
}
