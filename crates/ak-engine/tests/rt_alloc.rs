//! Fails if the audio callback body allocates or frees memory.
//!
//! This test binary installs a counting global allocator. The counter is
//! thread-local so other test threads can't pollute the measurement.

use std::sync::Arc;

use ak_engine::{Config, Processor, Stats};

#[global_allocator]
static A: ak_testing::CountingAllocator = ak_testing::CountingAllocator;

fn allocs() -> u64 {
    ak_testing::allocations()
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
