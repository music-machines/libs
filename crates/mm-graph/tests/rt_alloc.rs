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

#[test]
fn delay_compensation_does_not_allocate_while_latency_moves() {
    struct Late(std::sync::Arc<std::sync::atomic::AtomicUsize>);
    impl Node for Late {
        fn process(&mut self, input: &Buf, out: &mut Buf, frames: usize) {
            out.l[..frames].copy_from_slice(&input.l[..frames]);
            out.r[..frames].copy_from_slice(&input.r[..frames]);
        }
        fn latency(&self) -> usize {
            self.0.load(std::sync::atomic::Ordering::Relaxed)
        }
    }
    let latency = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(64));
    let mut g = GraphBuilder::new();
    let a = g.add(SineSource::new(440.0, 48_000.0, 0.3));
    let late = g.add(Late(latency.clone()));
    let meter = g.add(PeakMeter::new(MeterHandle::new()));
    let m = g.add(Bus);
    g.connect(a, late);
    g.connect(late, m);
    g.connect(a, meter);
    g.connect(meter, m);
    let mut c = g.compile(m, 512).unwrap();
    c.process(512).unwrap();
    let allocations = mm_testing::count_allocations(|| {
        for i in 0..2000 {
            latency.store((i * 137) % 100_000, std::sync::atomic::Ordering::Relaxed);
            c.process(512).unwrap();
            if i % 100 == 0 {
                c.flush_delays();
            }
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn a_sidechain_does_not_allocate() {
    struct Keyed;
    impl mm_graph::Node for Keyed {
        fn process(&mut self, _: &mm_graph::Buf, _: &mut mm_graph::Buf, _: usize) {}
        fn process_keyed(
            &mut self,
            _: u64,
            input: &mm_graph::Buf,
            key: &mm_graph::Buf,
            out: &mut mm_graph::Buf,
            frames: usize,
        ) {
            for i in 0..frames {
                out.l[i] = input.l[i] * key.l[i];
                out.r[i] = input.r[i] * key.r[i];
            }
        }
    }
    let mut g = mm_graph::GraphBuilder::new();
    let main = g.add(mm_graph::SineSource::new(220.0, 48_000.0, 0.5));
    let key = g.add(mm_graph::SineSource::new(2.0, 48_000.0, 1.0));
    let node = g.add(Keyed);
    g.connect(main, node);
    g.connect_key(key, node);
    let mut graph = g.compile(node, 512).unwrap();
    graph.process_at(0, 512).unwrap();
    let before = mm_testing::allocations();
    for block in 1..64 {
        graph.process_at(block * 512, 512).unwrap();
    }
    assert_eq!(mm_testing::allocations() - before, 0);
}
