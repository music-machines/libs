//! The count-in: clicks first, then the playhead moves, and recording waits.

use std::sync::Arc;

use mm_engine::{live, Recorder, RecorderConfig, StartAt, Stats};
use mm_graph::{Buf, GraphBuilder, Node};

#[global_allocator]
static A: mm_testing::CountingAllocator = mm_testing::CountingAllocator;

struct Ones;
impl Node for Ones {
    fn process(&mut self, _: &Buf, out: &mut Buf, n: usize) {
        out.l[..n].fill(1.0);
        out.r[..n].fill(1.0);
    }
}

fn player() -> (live::GraphPlayer, live::GraphHandle, Arc<live::Transport>) {
    let (player, mut handle, transport) = live::channel(48_000, 2, Arc::new(Stats::default()));
    let mut g = GraphBuilder::new();
    let one = g.add(Ones);
    handle.publish(g.compile(one, 512).unwrap());
    (player, handle, transport)
}

#[test]
fn clicks_play_before_the_playhead_moves_then_the_graph_starts_on_the_frame() {
    let (mut p, _handle, t) = player();
    t.seek(1000);
    t.count_in(2, 300.0, 2);
    t.play();
    let mut out = vec![0.0f32; 2 * 512];
    p.process(&mut out);
    assert_eq!(t.count_in_remaining(), 600 - 512);
    assert_eq!(t.position(), 1000, "playhead waits");
    assert!(out.iter().any(|&s| s != 0.0), "click is audible");
    assert!(
        out.iter().all(|&s| s.abs() < 1.0),
        "graph is not playing yet"
    );

    p.process(&mut out);
    assert_eq!(t.count_in_remaining(), 0);
    let frames: Vec<f32> = out.iter().step_by(2).copied().collect();
    assert!(frames[87].abs() < 1.0, "last count-in frame");
    assert_eq!(frames[88], 1.0, "graph starts exactly after 600 frames");
    assert_eq!(t.position(), 1000 + 512 - 88);
}

#[test]
fn cancelling_skips_the_rest() {
    let (mut p, _handle, t) = player();
    t.count_in(4, 1000.0, 4);
    t.play();
    let mut out = vec![0.0f32; 2 * 64];
    p.process(&mut out);
    t.count_in(0, 1000.0, 4);
    p.process(&mut out);
    assert_eq!(out[0], 1.0);
}

#[test]
fn the_recorder_waits_for_the_count_in_and_neither_side_allocates() {
    let (mut p, _handle, t) = player();
    let dir = std::env::temp_dir().join(format!("mm-countin-{}", std::process::id()));
    let mut cfg = RecorderConfig::new(&dir);
    cfg.transport = Some(t.clone());
    let (mut rec, mut input) = Recorder::new(cfg, 48_000, 1).unwrap();

    t.seek(4800);
    t.count_in(1, 1000.0, 4);
    t.play();
    rec.start(StartAt::Now).unwrap();
    let (mut out, inp) = (vec![0.0f32; 2 * 256], [0.25f32; 256]);
    let allocations = mm_testing::count_allocations(|| {
        for _ in 0..8 {
            input.process(&inp);
            p.process(&mut out);
        }
    });
    assert_eq!(allocations, 0);
    let take = rec.stop().unwrap();
    // Count-in is 1000 frames: inputs 1 to 4 see it unfinished, so capture
    // starts with the fifth, when the playhead has moved 24 frames.
    assert_eq!(take.start_frame, 4800 + 24);
    assert_eq!(take.frames, 4 * 256);
    std::fs::remove_dir_all(dir).ok();
}
