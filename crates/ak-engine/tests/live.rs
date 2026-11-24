use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;

use cadence_engine::live;
use cadence_engine::Stats;
use cadence_graph::{Buf, Bus, Compiled, GraphBuilder, Node};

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
fn allocs() -> u64 {
    ALLOCS.with(|c| c.get())
}

struct Const(f32, f32);
impl Node for Const {
    fn process(&mut self, _: &Buf, out: &mut Buf, n: usize) {
        out.l[..n].fill(self.0);
        out.r[..n].fill(self.1);
    }
}

fn graph(l: f32, r: f32, max_block: usize) -> Compiled {
    let mut g = GraphBuilder::new();
    let s = g.add(Const(l, r));
    let m = g.add(Bus);
    g.connect(s, m);
    g.compile(m, max_block).unwrap()
}

fn setup(ch: u16) -> (live::GraphPlayer, live::GraphHandle, Arc<live::Transport>) {
    live::channel(48_000, ch, Arc::new(Stats::default()))
}

#[test]
fn silent_until_playing_and_position_advances() {
    let (mut p, mut h, t) = setup(2);
    h.publish(graph(0.5, 0.5, 512));
    let mut buf = vec![1.0f32; 256 * 2];

    p.process(&mut buf);
    assert!(buf.iter().all(|&x| x == 0.0), "paused must be silent");
    assert_eq!(t.position(), 0);

    t.play();
    p.process(&mut buf);
    assert!(buf.iter().all(|&x| x == 0.5));
    assert_eq!(t.position(), 256);

    t.pause();
    p.process(&mut buf);
    assert_eq!(t.position(), 256);

    t.seek(1000);
    assert_eq!(t.position(), 1000);
}

#[test]
fn no_graph_means_silence() {
    let (mut p, _h, t) = setup(2);
    t.play();
    let mut buf = vec![1.0f32; 64 * 2];
    p.process(&mut buf);
    assert!(buf.iter().all(|&x| x == 0.0));
}

#[test]
fn published_graph_replaces_the_old_one() {
    let (mut p, mut h, t) = setup(2);
    t.play();
    let mut buf = vec![0.0f32; 128 * 2];

    h.publish(graph(0.25, 0.25, 512));
    p.process(&mut buf);
    assert_eq!(buf[0], 0.25);

    h.publish(graph(0.75, 0.75, 512));
    p.process(&mut buf);
    assert_eq!(buf[0], 0.75);

    assert_eq!(
        h.collect(),
        1,
        "old graph comes back for the control thread to free"
    );
    assert_eq!(h.collect(), 0);
}

#[test]
fn only_the_latest_pending_graph_is_installed() {
    let (mut p, mut h, t) = setup(2);
    t.play();
    h.publish(graph(0.1, 0.1, 64));
    h.publish(graph(0.2, 0.2, 64));
    h.publish(graph(0.3, 0.3, 64));
    let mut buf = vec![0.0f32; 32 * 2];
    p.process(&mut buf);
    assert!((buf[0] - 0.3).abs() < 1e-6);
    assert_eq!(
        h.collect(),
        0,
        "skipped graphs were freed by publish, not retired"
    );
}

#[test]
fn channel_mapping() {
    let (mut p, mut h, t) = setup(1);
    t.play();
    h.publish(graph(0.2, 0.6, 64));
    let mut mono = vec![0.0f32; 16];
    p.process(&mut mono);
    assert!((mono[0] - 0.4).abs() < 1e-6);

    let (mut p, mut h, t) = setup(4);
    t.play();
    h.publish(graph(0.2, 0.6, 64));
    let mut quad = vec![9.0f32; 16 * 4];
    p.process(&mut quad);
    assert_eq!(&quad[..4], &[0.2, 0.6, 0.0, 0.0]);
}

#[test]
fn callback_larger_than_max_block_is_chunked() {
    let (mut p, mut h, t) = setup(2);
    t.play();
    h.publish(graph(0.5, 0.5, 64));
    let mut buf = vec![0.0f32; 1000 * 2];
    p.process(&mut buf);
    assert!(buf.iter().all(|&x| x == 0.5));
    assert_eq!(t.position(), 1000);
}

#[test]
fn processing_and_swapping_never_allocate() {
    let (mut p, mut h, t) = setup(2);
    t.play();
    let mut buf = vec![0.0f32; 512 * 2];
    h.publish(graph(0.1, 0.1, 512));
    p.process(&mut buf); // install the first graph

    // Several swaps, each followed by a measured callback that installs it and
    // retires the previous graph.
    for i in 0..6 {
        h.publish(graph(0.2 + i as f32 * 0.1, 0.0, 512));
        let before = allocs();
        for _ in 0..50 {
            p.process(&mut buf);
        }
        assert_eq!(
            allocs() - before,
            0,
            "audio thread allocated or freed (swap {i})"
        );
        h.collect();
    }
}

#[test]
fn full_retire_queue_defers_the_swap_rather_than_freeing_on_the_audio_thread() {
    let (mut p, mut h, t) = setup(2);
    t.play();
    let mut buf = vec![0.0f32; 64 * 2];

    // Install graph #1, then keep swapping without collecting. Each swap retires
    // the previous graph until the 8-slot queue is full.
    h.publish_without_collect(graph(0.01, 0.0, 64));
    p.process(&mut buf);
    for i in 2..=9 {
        h.publish_without_collect(graph(0.01 * i as f32, 0.0, 64));
        let before = allocs();
        p.process(&mut buf);
        assert_eq!(allocs() - before, 0);
        assert!(
            (buf[0] - 0.01 * i as f32).abs() < 1e-6,
            "swap {i} installed"
        );
    }

    // Queue is now full (8 retired). The next graph must NOT be installed.
    h.publish_without_collect(graph(0.5, 0.0, 64));
    let before = allocs();
    p.process(&mut buf);
    assert_eq!(allocs() - before, 0, "deferred swap must not free anything");
    assert!(
        (buf[0] - 0.09).abs() < 1e-6,
        "still playing the previous graph"
    );

    // Once the control thread collects, the pending graph is picked up.
    assert_eq!(h.collect(), 8);
    p.process(&mut buf);
    assert_eq!(buf[0], 0.5);
}
