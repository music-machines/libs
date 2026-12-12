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

#[test]
fn pan_node_does_not_allocate_while_moving() {
    let handle = PanHandle::new(0.0);
    let mut g = GraphBuilder::new();
    let a = g.add(SineSource::new(440.0, 48_000.0, 0.3));
    let pan = g.add(Pan::new(handle.clone(), 48_000.0));
    g.connect(a, pan);
    let mut c = g.compile(pan, 512).unwrap();
    c.process(512).unwrap();

    let allocations = mm_testing::count_allocations(|| {
        for i in 0..1000 {
            handle.set(if i % 3 == 0 { -1.0 } else { 0.7 });
            c.process(512).unwrap();
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn fader_node_does_not_allocate_while_moving() {
    let handle = FaderHandle::new(1.0, 0.0);
    let mut g = GraphBuilder::new();
    let a = g.add(SineSource::new(440.0, 48_000.0, 0.3));
    let fader = g.add(Fader::new(handle.clone(), 48_000.0));
    g.connect(a, fader);
    let mut c = g.compile(fader, 512).unwrap();
    c.process(512).unwrap();
    let allocations = mm_testing::count_allocations(|| {
        for i in 0..1000 {
            handle.set(
                if i % 2 == 0 { 0.2 } else { 1.5 },
                (i % 7) as f32 / 3.0 - 1.0,
            );
            c.process(512).unwrap();
        }
    });
    assert_eq!(allocations, 0);
}
