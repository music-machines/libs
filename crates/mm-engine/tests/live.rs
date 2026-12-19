use std::sync::Arc;

use mm_engine::live;
use mm_engine::Stats;
use mm_graph::{Buf, Bus, Compiled, GraphBuilder, Node};

#[global_allocator]
static A: mm_testing::CountingAllocator = mm_testing::CountingAllocator;
fn allocs() -> u64 {
    mm_testing::allocations()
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

/// Writes the timeline position of each frame, so output shows exactly where
/// the transport read from.
struct PositionRamp;
impl Node for PositionRamp {
    fn process(&mut self, _: &Buf, _: &mut Buf, _: usize) {}
    fn process_at(&mut self, position: u64, _: &Buf, out: &mut Buf, n: usize) {
        for i in 0..n {
            out.l[i] = (position + i as u64) as f32;
            out.r[i] = -((position + i as u64) as f32);
        }
    }
}

fn ramp_graph(max_block: usize) -> Compiled {
    let mut g = GraphBuilder::new();
    let s = g.add(PositionRamp);
    let m = g.add(Bus);
    g.connect(s, m);
    g.compile(m, max_block).unwrap()
}

/// Render `total` frames from `start` in callbacks of `block` frames.
fn render(
    block: usize,
    max_block: usize,
    total: usize,
    setup_t: impl Fn(&live::Transport),
) -> Vec<f32> {
    let (mut p, mut h, t) = setup(2);
    h.publish(ramp_graph(max_block));
    setup_t(&t);
    t.play();
    let mut out = Vec::new();
    let mut buf = vec![0.0f32; block * 2];
    while out.len() < total * 2 {
        p.process(&mut buf);
        out.extend_from_slice(&buf);
    }
    out.truncate(total * 2);
    out
}

#[test]
fn loop_wraps_on_the_exact_frame_for_any_block_size() {
    let (start, end, total) = (100u64, 300u64, 1_000usize);
    let expected: Vec<f32> = {
        let mut pos = 0u64;
        (0..total)
            .flat_map(|_| {
                let v = pos as f32;
                pos += 1;
                if pos == end {
                    pos = start;
                }
                [v, -v]
            })
            .collect()
    };
    for block in [1, 3, 7, 64, 199, 200, 201, 512, 1000] {
        for max_block in [64, 512] {
            let got = render(block, max_block, total, |t| {
                t.seek(0);
                assert!(t.set_loop(start, end));
            });
            assert_eq!(got, expected, "block {block}, max_block {max_block}");
        }
    }
}

#[test]
fn loop_shorter_than_a_block_wraps_repeatedly() {
    let got = render(64, 16, 30, |t| {
        t.set_loop(2, 5);
    });
    let want: Vec<f32> = [
        0, 1, 2, 3, 4, 2, 3, 4, 2, 3, 4, 2, 3, 4, 2, 3, 4, 2, 3, 4, 2, 3, 4, 2, 3, 4, 2, 3, 4, 2,
    ]
    .into_iter()
    .flat_map(|v| [v as f32, -(v as f32)])
    .collect();
    assert_eq!(got, want);
}

#[test]
fn position_stays_inside_the_loop_and_a_late_playhead_plays_on() {
    let (mut p, mut h, t) = setup(2);
    h.publish(ramp_graph(64));
    t.set_loop(10, 20);
    t.play();
    let mut buf = vec![0.0f32; 7 * 2];
    for _ in 0..100 {
        p.process(&mut buf);
        assert!((10..20).contains(&t.position()) || t.position() < 10);
    }
    // Seeking past the loop end: no wrapping from there.
    t.seek(500);
    p.process(&mut buf);
    assert_eq!(t.position(), 507);
    assert_eq!(buf[0], 500.0);

    // Clearing the loop lets the playhead run on.
    t.seek(10);
    t.clear_loop();
    assert_eq!(t.loop_range(), None);
    for _ in 0..10 {
        p.process(&mut buf);
    }
    assert_eq!(t.position(), 80);
}

#[test]
fn empty_loop_range_is_rejected() {
    let t = live::Transport::new();
    assert!(!t.set_loop(5, 5));
    assert!(!t.set_loop(9, 5));
    assert_eq!(t.loop_range(), None);
    assert!(t.set_loop(5, 9));
    assert_eq!(t.loop_range(), Some(live::LoopRange { start: 5, end: 9 }));
}

#[test]
fn looping_never_allocates_even_when_the_loop_changes() {
    let (mut p, mut h, t) = setup(2);
    h.publish(ramp_graph(64));
    t.play();
    let mut buf = vec![0.0f32; 512 * 2];
    p.process(&mut buf); // warm up
    let before = allocs();
    for i in 0..2000u64 {
        if i % 50 == 0 {
            t.set_loop(i % 7, 100 + i % 300);
        }
        if i % 333 == 0 {
            t.clear_loop();
        }
        p.process(&mut buf);
    }
    assert_eq!(
        allocs() - before,
        0,
        "looping allocated on the audio thread"
    );
}

/// A position ramp that claims to answer this late.
struct LateRamp(usize);
impl Node for LateRamp {
    fn process(&mut self, _: &Buf, _: &mut Buf, _: usize) {}
    fn process_at(&mut self, position: u64, input: &Buf, out: &mut Buf, n: usize) {
        PositionRamp.process_at(position, input, out, n);
    }
    fn latency(&self) -> usize {
        self.0
    }
}

#[test]
fn the_heard_position_lags_by_the_graphs_latency() {
    let (mut p, mut h, t) = setup(2);
    let mut g = GraphBuilder::new();
    let s = g.add(LateRamp(100));
    h.publish(g.compile(s, 64).unwrap());
    let mut buf = vec![0.0f32; 128];
    t.seek(1000);
    assert_eq!(t.heard_position(), 1000, "paused");
    t.play();
    p.process(&mut buf);
    assert_eq!((t.latency(), t.position()), (100, 1064));
    assert_eq!(
        t.heard_position(),
        1000,
        "nothing before the start is heard"
    );
    p.process(&mut buf);
    assert_eq!(t.heard_position(), 1028);

    // Round a loop, what is heard is still the end of it.
    assert!(t.set_loop(1000, 1200));
    p.process(&mut buf);
    assert_eq!(t.position(), 1192);
    assert_eq!(t.heard_position(), 1092);
    p.process(&mut buf);
    assert_eq!(t.position(), 1056);
    assert_eq!(t.heard_position(), 1156);

    t.pause();
    assert_eq!(t.heard_position(), 1056);
}

#[test]
fn the_clock_counts_the_times_round_a_loop() {
    let (mut p, mut h, t) = setup(2);
    h.publish(graph(0.0, 0.0, 512));
    assert!(t.set_loop(0, 700));
    t.play();
    let mut buf = vec![0.0f32; 256 * 2];
    // The count is as of the block's start: blocks of 256 begin at 0, 256, 512,
    // then 68 on the next time round.
    let counts: Vec<u64> = (0..7)
        .map(|_| {
            p.process(&mut buf);
            t.position_and_loops_at(std::time::Instant::now(), 48_000)
                .unwrap()
                .1
        })
        .collect();
    assert_eq!(counts, [0, 0, 0, 1, 1, 1, 2]);
}
