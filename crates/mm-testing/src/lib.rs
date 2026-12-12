//! Test support: prove that audio-thread code does not allocate or free.
//!
//! Install the allocator once in an integration test binary:
//!
//! ```ignore
//! #[global_allocator]
//! static ALLOCATOR: mm_testing::CountingAllocator = mm_testing::CountingAllocator;
//!
//! assert_eq!(mm_testing::count_allocations(|| graph.process(512)), 0);
//! ```
//!
//! The counter is thread-local, so other test threads cannot pollute it. Without
//! the `#[global_allocator]` line every count is zero, so also assert once that
//! an allocating closure counts above zero.

pub mod sf2;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! { static EVENTS: Cell<u64> = const { Cell::new(0) }; }

fn count() {
    let _ = EVENTS.try_with(|c| c.set(c.get() + 1));
}

pub struct CountingAllocator;

// SAFETY: every call is forwarded unchanged to `System`.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        System.alloc(layout)
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        count();
        System.dealloc(ptr, layout)
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count();
        System.realloc(ptr, layout, new_size)
    }
}

/// Allocations, frees and reallocations made by this thread so far.
pub fn allocations() -> u64 {
    EVENTS.with(Cell::get)
}

/// How many of those happen while running `f`.
pub fn count_allocations(f: impl FnOnce()) -> u64 {
    let before = allocations();
    f();
    allocations() - before
}
