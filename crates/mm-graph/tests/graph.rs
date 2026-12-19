use mm_graph::*;

struct Const(f32);
impl Node for Const {
    fn process(&mut self, _: &Buf, out: &mut Buf, n: usize) {
        out.l[..n].fill(self.0);
        out.r[..n].fill(self.0);
    }
}

#[test]
fn sums_inputs_and_applies_gain() {
    let mut g = GraphBuilder::new();
    let a = g.add(Const(0.25));
    let b = g.add(Const(0.5));
    let gain = g.add(Gain(2.0));
    let master = g.add(Bus);
    g.connect(a, master);
    g.connect(b, gain);
    g.connect(gain, master);
    let mut c = g.compile(master, 64).unwrap();
    let out = c.process(64).unwrap();
    assert!(out.l[..64].iter().all(|&x| (x - 1.25).abs() < 1e-6));
}

#[test]
fn insertion_order_does_not_matter() {
    // Master added first, sources later: topological sort must still work.
    let mut g = GraphBuilder::new();
    let master = g.add(Bus);
    let a = g.add(Const(1.0));
    g.connect(a, master);
    let mut c = g.compile(master, 8).unwrap();
    assert_eq!(c.process(8).unwrap().l[0], 1.0);
}

#[test]
fn detects_cycles() {
    let mut g = GraphBuilder::new();
    let a = g.add(Bus);
    let b = g.add(Bus);
    g.connect(a, b);
    g.connect(b, a);
    assert_eq!(g.compile(a, 8).err(), Some(GraphError::Cycle));
}

#[test]
fn rejects_oversized_blocks() {
    let mut g = GraphBuilder::new();
    let a = g.add(Bus);
    let mut c = g.compile(a, 8).unwrap();
    assert_eq!(c.process(9).err(), Some(GraphError::BlockTooLarge));
}

#[test]
fn output_is_deterministic_across_block_sizes() {
    fn render(block: usize) -> Vec<f32> {
        let mut g = GraphBuilder::new();
        let s = g.add(SineSource::new(440.0, 48_000.0, 0.5));
        let m = g.add(Bus);
        g.connect(s, m);
        let mut c = g.compile(m, 512).unwrap();
        let mut out = Vec::new();
        while out.len() < 4800 {
            out.extend_from_slice(&c.process(block).unwrap().l[..block]);
        }
        out.truncate(4800);
        out
    }
    assert_eq!(render(64), render(480));
}

#[test]
fn peak_meter_passes_audio_through_and_reports_the_peak() {
    let mut g = GraphBuilder::new();
    let src = g.add(Const(0.25));
    let handle = MeterHandle::new();
    let meter = g.add(PeakMeter::new(handle.clone()));
    g.connect(src, meter);
    let mut c = g.compile(meter, 64).unwrap();

    let out = c.process(64).unwrap();
    assert!(out.l[..64].iter().all(|&x| x == 0.25), "audio unchanged");
    assert_eq!(handle.take(), 0.25);
    assert_eq!(handle.take(), 0.0, "take resets the peak");

    c.process(10).unwrap();
    c.process(10).unwrap();
    assert_eq!(handle.take(), 0.25, "peak holds across blocks until taken");
}

#[test]
fn peak_meter_sees_negative_samples_and_ignores_nan() {
    struct Src(f32);
    impl Node for Src {
        fn process(&mut self, _: &Buf, out: &mut Buf, n: usize) {
            out.l[..n].fill(self.0);
            out.r[..n].fill(0.0);
        }
    }
    for (level, expected) in [(-0.7f32, 0.7f32), (f32::NAN, 0.0), (f32::INFINITY, 0.0)] {
        let mut g = GraphBuilder::new();
        let s = g.add(Src(level));
        let h = MeterHandle::new();
        let m = g.add(PeakMeter::new(h.clone()));
        g.connect(s, m);
        let mut c = g.compile(m, 8).unwrap();
        c.process(8).unwrap();
        assert_eq!(h.take(), expected, "input {level}");
    }
}

struct Ones;
impl Node for Ones {
    fn process(&mut self, _: &Buf, out: &mut Buf, n: usize) {
        out.l[..n].fill(1.0);
        out.r[..n].fill(1.0);
    }
}

fn pan_graph(handle: PanHandle) -> Compiled {
    let mut g = GraphBuilder::new();
    let src = g.add(Ones);
    let pan = g.add(Pan::new(handle, 48_000.0));
    g.connect(src, pan);
    g.compile(pan, 128).unwrap()
}

#[test]
fn pan_node_balances_and_never_boosts() {
    let mut c = pan_graph(PanHandle::new(0.5));
    let out = c.process(128).unwrap();
    assert!(out.l[..128].iter().all(|&x| x == 0.5));
    assert!(out.r[..128].iter().all(|&x| x == 1.0));
    let mut c = pan_graph(PanHandle::new(0.0));
    let out = c.process(128).unwrap();
    assert!(out.l[..128].iter().chain(&out.r[..128]).all(|&x| x == 1.0));
}

#[test]
fn pan_node_ramps_across_blocks_without_a_jump() {
    let handle = PanHandle::new(0.0);
    let mut c = pan_graph(handle.clone());
    c.process(128).unwrap();
    handle.set(1.0);
    // The ramp takes 480 frames, so it spans several 128-frame blocks.
    let mut left = Vec::new();
    for _ in 0..5 {
        left.extend_from_slice(&c.process(128).unwrap().l[..128]);
    }
    assert_eq!(left[0], 1.0, "the first frame still has the old gain");
    let biggest_step = left
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0.0, f32::max);
    assert!(biggest_step < 0.01, "no jumps: {biggest_step}");
    assert!(left.windows(2).all(|w| w[1] <= w[0]));
    assert_eq!(left[639], 0.0);
}

#[test]
fn fader_applies_gain_and_balance_and_ramps_without_a_jump() {
    let handle = FaderHandle::new(0.5, 0.5);
    let mut g = GraphBuilder::new();
    let src = g.add(Ones);
    let fader = g.add(Fader::new(handle.clone(), 48_000.0));
    g.connect(src, fader);
    let mut c = g.compile(fader, 128).unwrap();
    let out = c.process(128).unwrap();
    assert!(out.l[..128].iter().all(|&x| x == 0.25));
    assert!(out.r[..128].iter().all(|&x| x == 0.5));

    handle.set(1.0, 0.0);
    let mut left = Vec::new();
    for _ in 0..5 {
        left.extend_from_slice(&c.process(128).unwrap().l[..128]);
    }
    assert_eq!(left[0], 0.25, "the first frame keeps the old gain");
    assert!(left.windows(2).all(|w| w[1] >= w[0]));
    let biggest = left.windows(2).map(|w| w[1] - w[0]).fold(0.0, f32::max);
    assert!(biggest < 0.01, "no jumps: {biggest}");
    assert_eq!(left[639], 1.0);
}

#[test]
fn fader_output_does_not_depend_on_the_block_size() {
    fn render(block: usize) -> Vec<f32> {
        let handle = FaderHandle::new(1.0, 0.0);
        let mut g = GraphBuilder::new();
        let src = g.add(Ones);
        let fader = g.add(Fader::new(handle.clone(), 48_000.0));
        g.connect(src, fader);
        let mut c = g.compile(fader, 512).unwrap();
        let mut out = Vec::new();
        for i in 0..(1200 / block) {
            if i * block == 600 {
                handle.set(0.25, -0.6);
            }
            out.extend_from_slice(&c.process(block).unwrap().r[..block]);
        }
        out
    }
    // The change lands at frame 600 in both renders.
    assert_eq!(render(100), render(200));
}

#[test]
fn a_meter_reads_each_side_and_starts_over() {
    let handle = MeterHandle::new();
    let mut meter = PeakMeter::new(handle.clone());
    let input = Buf {
        l: vec![0.5, -0.5, 0.5, -0.5],
        r: vec![0.0, -0.8, 0.0, 0.0],
    };
    let mut out = Buf {
        l: vec![0.0; 4],
        r: vec![0.0; 4],
    };
    meter.process(&input, &mut out, 4);
    let level = handle.take_stereo();
    assert_eq!(level.peak, [0.5, 0.8]);
    assert!((level.rms[0] - 0.5).abs() < 1e-6, "{level:?}");
    assert!((level.rms[1] - 0.4).abs() < 1e-6, "{level:?}");
    assert_eq!(handle.take_stereo(), StereoLevel::default());
}
