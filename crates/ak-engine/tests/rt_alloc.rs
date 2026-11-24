//! Fails if the audio callback body allocates or frees memory.
//!
//! This test binary installs a counting global allocator. The counter is
//! thread-local so other test threads can't pollute the measurement.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;

use cadence_engine::{Config, Processor, Stats};

struct Counting;

thread_local! {
    static ALLOCS: Cell<u64> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let _ = ALLOCS.try_with(|c| c.set(c.get() + 1));
        System.alloc(l)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        let _ = ALLOCS.try_with(|c| c.set(c.get() + 1));
        System.dealloc(p, l)
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        let _ = ALLOCS.try_with(|c| c.set(c.get() + 1));
        System.realloc(p, l, n)
    }
}

#[global_allocator]
static A: Counting = Counting;

fn allocs() -> u64 {
    ALLOCS.with(|c| c.get())
}

#[test]
fn process_does_not_allocate() {
    let mut p = Processor::new(&Config::new(), 48_000, 2, Arc::new(Stats::default()));
    let mut buf = vec![0.0f32; 512 * 2];
    p.process(&mut buf); // warm up

    let before = allocs();
    for _ in 0..1000 {
        p.process(&mut buf);
    }
    assert_eq!(allocs() - before, 0, "audio callback allocated");
}

#[test]
fn counter_detects_allocation() {
    // Guards against the harness silently measuring nothing.
    let before = allocs();
    let v = std::hint::black_box(vec![1u8; 64]);
    drop(v);
    assert!(allocs() > before);
}
