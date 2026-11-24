use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use cadence_graph::*;

struct Counting;
thread_local! { static ALLOCS: Cell<u64> = const { Cell::new(0) }; }
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let _ = ALLOCS.try_with(|c| c.set(c.get() + 1));
        System.alloc(l)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        let _ = ALLOCS.try_with(|c| c.set(c.get() + 1));
        System.dealloc(p, l)
    }
}
#[global_allocator]
static A: Counting = Counting;

#[test]
fn graph_process_does_not_allocate() {
    let mut g = GraphBuilder::new();
    let a = g.add(SineSource::new(440.0, 48_000.0, 0.3));
    let b = g.add(SineSource::new(660.0, 48_000.0, 0.3));
    let gain = g.add(Gain(0.5));
    let m = g.add(Bus);
    g.connect(a, gain);
    g.connect(b, gain);
    g.connect(gain, m);
    let mut c = g.compile(m, 512).unwrap();
    c.process(512).unwrap();

    let before = ALLOCS.with(|c| c.get());
    for _ in 0..1000 {
        c.process(512).unwrap();
    }
    assert_eq!(ALLOCS.with(|c| c.get()) - before, 0);
}
