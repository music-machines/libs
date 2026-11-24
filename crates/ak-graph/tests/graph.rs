use cadence_graph::*;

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
