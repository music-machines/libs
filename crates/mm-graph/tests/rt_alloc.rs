use mm_graph::*;

#[global_allocator]
static A: mm_testing::CountingAllocator = mm_testing::CountingAllocator;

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

    let before = mm_testing::allocations();
    for _ in 0..1000 {
        c.process(512).unwrap();
    }
    assert_eq!(mm_testing::allocations() - before, 0);
}
