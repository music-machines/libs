//! Delay compensation: paths of different latency meet sample-aligned.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use mm_graph::{Buf, Bus, Compiled, Gain, GraphBuilder, MeterHandle, Node, PeakMeter};

/// An impulse at timeline frame `at`, on both channels.
struct Impulse {
    at: u64,
}

impl Node for Impulse {
    fn process(&mut self, _: &Buf, _: &mut Buf, _: usize) {}

    fn process_at(&mut self, position: u64, _: &Buf, out: &mut Buf, frames: usize) {
        for i in 0..frames {
            let s = f32::from(u8::from(position + i as u64 == self.at));
            (out.l[i], out.r[i]) = (s, s);
        }
    }
}

/// Delays by however many frames `length` says, and says so.
struct Delay {
    length: Arc<AtomicUsize>,
    ring: Vec<f32>,
    write: usize,
}

impl Delay {
    fn new(length: &Arc<AtomicUsize>) -> Self {
        Self {
            length: length.clone(),
            ring: vec![0.0; 1 << 17],
            write: 0,
        }
    }
}

impl Node for Delay {
    fn process(&mut self, input: &Buf, out: &mut Buf, frames: usize) {
        let (length, mask) = (self.length.load(Ordering::Relaxed), self.ring.len() - 1);
        for i in 0..frames {
            self.ring[self.write & mask] = input.l[i];
            let s = self.ring[self.write.wrapping_sub(length) & mask];
            (out.l[i], out.r[i]) = (s, s);
            self.write += 1;
        }
    }

    fn latency(&self) -> usize {
        self.length.load(Ordering::Relaxed)
    }
}

/// Remembers the position it was last given.
struct Positions(Arc<AtomicU64>, Arc<AtomicUsize>);

impl Node for Positions {
    fn process(&mut self, _: &Buf, _: &mut Buf, _: usize) {}

    fn process_at(&mut self, position: u64, input: &Buf, out: &mut Buf, frames: usize) {
        self.0.store(position, Ordering::Relaxed);
        out.l[..frames].copy_from_slice(&input.l[..frames]);
        out.r[..frames].copy_from_slice(&input.r[..frames]);
    }

    fn set_preroll(&mut self, frames: usize) {
        self.1.store(frames, Ordering::Relaxed);
    }
}

/// The left channel of `frames` frames from `start`, in blocks of `block`.
fn run(graph: &mut Compiled, start: u64, frames: usize, block: usize) -> Vec<f32> {
    let mut out = Vec::new();
    while out.len() < frames {
        let n = block.min(frames - out.len());
        let buf = graph.process_at(start + out.len() as u64, n).unwrap();
        out.extend_from_slice(&buf.l[..n]);
    }
    out
}

fn sounding(out: &[f32]) -> Vec<(usize, f32)> {
    out.iter()
        .enumerate()
        .filter(|(_, &s)| s != 0.0)
        .map(|(i, &s)| (i, s))
        .collect()
}

#[test]
fn a_delayed_bus_and_a_direct_path_stay_aligned() {
    for block in [1, 7, 64, 512] {
        let length = Arc::new(AtomicUsize::new(300));
        let mut g = GraphBuilder::new();
        let source = g.add(Impulse { at: 10 });
        let direct = g.add(Gain(1.0));
        let delay = g.add(Delay::new(&length));
        let master = g.add(Bus);
        g.connect(source, direct);
        g.connect(source, delay);
        g.connect(direct, master);
        g.connect(delay, master);
        let mut graph = g.compile(master, 512).unwrap();
        assert_eq!(graph.latency(), 300);
        assert_eq!(sounding(&run(&mut graph, 0, 1000, block)), [(310, 2.0)]);
    }
}

#[test]
fn latency_adds_up_through_buses() {
    // Sources into a delayed bus, which joins another delayed path and a dry one.
    let (a, b) = (
        Arc::new(AtomicUsize::new(100)),
        Arc::new(AtomicUsize::new(1000)),
    );
    let mut g = GraphBuilder::new();
    let source = g.add(Impulse { at: 0 });
    let bus = g.add(Bus);
    let first = g.add(Delay::new(&a));
    let after = g.add(Delay::new(&a));
    let slow = g.add(Delay::new(&b));
    let master = g.add(Bus);
    g.connect(source, first);
    g.connect(first, bus);
    g.connect(source, bus);
    g.connect(bus, after);
    g.connect(after, master);
    g.connect(source, slow);
    g.connect(slow, master);
    g.connect(source, master);
    let mut graph = g.compile(master, 256).unwrap();
    assert_eq!(graph.latency(), 1000);
    assert_eq!(sounding(&run(&mut graph, 0, 1500, 256)), [(1000, 4.0)]);
}

#[test]
fn a_latency_that_changes_while_playing_is_followed() {
    let length = Arc::new(AtomicUsize::new(0));
    let mut g = GraphBuilder::new();
    let source = g.add(Impulse { at: 5000 });
    let delay = g.add(Delay::new(&length));
    let master = g.add(Bus);
    g.connect(source, delay);
    g.connect(delay, master);
    g.connect(source, master);
    let mut graph = g.compile(master, 512).unwrap();
    let handle = graph.latency_handle();
    run(&mut graph, 0, 2048, 512);
    assert_eq!(handle.frames(), 0);

    length.store(700, Ordering::Relaxed);
    let out = run(&mut graph, 2048, 8192, 512);
    assert_eq!(handle.frames(), 700);
    assert!(!handle.is_short());
    assert_eq!(sounding(&out), [(5000 + 700 - 2048, 2.0)]);

    // Past what the line was made for: say so, rather than pretend.
    length.store(50_000, Ordering::Relaxed);
    graph.process_at(20_000, 512).unwrap();
    assert!(handle.is_short());
}

#[test]
fn flushing_drops_what_the_delay_lines_hold() {
    let length = Arc::new(AtomicUsize::new(600));
    let mut g = GraphBuilder::new();
    let source = g.add(Impulse { at: 0 });
    let delay = g.add(Delay::new(&length));
    let master = g.add(Bus);
    g.connect(source, delay);
    g.connect(delay, master);
    g.connect(source, master);
    let mut graph = g.compile(master, 256).unwrap();
    run(&mut graph, 0, 256, 256);
    graph.flush_delays();
    // The direct copy is gone; the one inside the node is the node's own.
    assert_eq!(sounding(&run(&mut graph, 10_000, 1024, 256)), [(344, 1.0)]);
}

#[test]
fn nodes_are_told_the_position_of_what_they_are_given() {
    let length = Arc::new(AtomicUsize::new(48));
    let seen = Arc::new(AtomicU64::new(0));
    let mut g = GraphBuilder::new();
    let source = g.add(Impulse { at: 0 });
    let delay = g.add(Delay::new(&length));
    let preroll = Arc::new(AtomicUsize::new(99));
    let after = g.add(Positions(seen.clone(), preroll.clone()));
    g.connect(source, delay);
    g.connect(delay, after);
    let mut graph = g.compile(after, 64).unwrap();
    graph.process_at(1000, 64).unwrap();
    assert_eq!(seen.load(Ordering::Relaxed), 952);
    assert_eq!(preroll.load(Ordering::Relaxed), 0);
    graph.process_at(20, 64).unwrap();
    assert_eq!(seen.load(Ordering::Relaxed), 0);
    assert_eq!(preroll.load(Ordering::Relaxed), 28);
    graph.process_at(0, 64).unwrap();
    assert_eq!(seen.load(Ordering::Relaxed), 0, "never before the start");
}

#[test]
fn a_meter_shows_a_peak_when_it_is_heard() {
    let length = Arc::new(AtomicUsize::new(1000));
    let level = MeterHandle::new();
    let mut g = GraphBuilder::new();
    let source = g.add(Impulse { at: 0 });
    let meter = g.add(PeakMeter::new(level.clone()));
    let slow = g.add(Delay::new(&length));
    let master = g.add(Bus);
    g.connect(source, meter);
    g.connect(meter, master);
    g.connect(source, slow);
    g.connect(slow, master);
    let mut graph = g.compile(master, 256).unwrap();
    // The impulse passes the meter at once but is heard at frame 1000.
    let mut heard = Vec::new();
    for block in 0..6 {
        graph.process_at(block * 256, 256).unwrap();
        heard.push(level.take());
    }
    assert_eq!(heard, [0.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
}
