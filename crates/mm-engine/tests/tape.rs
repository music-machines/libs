//! Varispeed, winding and scrubbing: what is heard and where the playhead goes.

use std::sync::Arc;

use mm_engine::{live, Stats};
use mm_graph::{Buf, Bus, Compiled, GraphBuilder, Node};

#[global_allocator]
static A: mm_testing::CountingAllocator = mm_testing::CountingAllocator;

const RATE: u32 = 48_000;
/// A snippet: a twenty-fifth of a second.
const GRAIN: usize = 1920;
const FADE: usize = 240;

/// A source whose every frame says where on the timeline it is.
struct Ramp;
impl Node for Ramp {
    fn process(&mut self, _: &Buf, out: &mut Buf, n: usize) {
        out.l[..n].fill(0.0);
        out.r[..n].fill(0.0);
    }
    fn process_at(&mut self, position: u64, _: &Buf, out: &mut Buf, n: usize) {
        for i in 0..n {
            out.l[i] = (position + i as u64) as f32;
            out.r[i] = -out.l[i];
        }
    }
}

fn graph() -> Compiled {
    let mut g = GraphBuilder::new();
    let s = g.add(Ramp);
    let m = g.add(Bus);
    g.connect(s, m);
    g.compile(m, 512).unwrap()
}

fn setup() -> (live::GraphPlayer, live::GraphHandle, Arc<live::Transport>) {
    let (p, mut h, t) = live::channel(RATE, 2, Arc::new(Stats::default()));
    h.publish(graph());
    (p, h, t)
}

/// The left channel of `frames` frames, in callbacks of `block`.
fn hear(p: &mut live::GraphPlayer, frames: usize, block: usize) -> Vec<f32> {
    let mut out = Vec::new();
    let mut buf = vec![0.0f32; block * 2];
    while out.len() < frames {
        p.process(&mut buf);
        out.extend(buf.iter().step_by(2));
    }
    out.truncate(frames);
    out
}

#[test]
fn a_faster_or_slower_timeline_is_read_at_that_rate() {
    for (speed, block) in [(2.0, 512), (0.5, 64), (1.5, 2000), (4.0, 8192)] {
        let (mut p, _h, t) = setup();
        t.seek(1000);
        t.set_speed(speed);
        t.play();
        let heard = hear(&mut p, block * 3, block);
        for (i, &x) in heard.iter().enumerate().skip(4) {
            let want = 1000.0 + i as f64 * speed;
            assert!((f64::from(x) - want).abs() < 0.01, "{speed} at {i}: {x}");
        }
        assert_eq!(t.position(), 1000 + (heard.len() as f64 * speed) as u64);
    }
}

#[test]
fn speed_changes_carry_on_from_the_same_place() {
    let (mut p, _h, t) = setup();
    t.play();
    hear(&mut p, 512, 512);
    t.set_speed(2.0);
    let fast = hear(&mut p, 512, 512);
    assert_eq!((fast[0], fast[10]), (512.0, 532.0));
    assert_eq!(t.position(), 1536);
    t.set_speed(1.0);
    let plain = hear(&mut p, 512, 512);
    assert_eq!((plain[0], plain[511]), (1536.0, 2047.0));
    // A seek while fast is taken up at once.
    t.set_speed(2.0);
    hear(&mut p, 512, 512);
    t.seek(100);
    assert_eq!(hear(&mut p, 512, 512)[1], 102.0);
    assert_eq!(t.speed(), 2.0);
    t.set_speed(100.0);
    assert_eq!(t.speed(), mm_engine::MAX_SPEED);
}

#[test]
fn a_loop_goes_round_at_any_speed() {
    let (mut p, _h, t) = setup();
    assert!(t.set_loop(100, 400));
    t.seek(100);
    t.set_speed(2.0);
    t.play();
    let heard = hear(&mut p, 600, 600);
    assert_eq!(heard[149], 398.0);
    assert_eq!(heard[151], 102.0);
    assert_eq!(t.loops(), 4);
    assert_eq!(t.position(), 100);
}

#[test]
fn winding_sounds_snippets_and_moves_the_playhead() {
    let (mut p, _h, t) = setup();
    t.seek(48_000);
    t.set_shuttle(4.0);
    let heard = hear(&mut p, 4 * GRAIN, 256);
    // The first snippet is still being made.
    assert!(heard[..GRAIN].iter().all(|&x| x == 0.0));
    // Each starts four snippets on from the last, and plays at twice speed.
    for n in 1..4 {
        let start = 48_000.0 + (n - 1) as f32 * 4.0 * GRAIN as f32;
        let at = n * GRAIN + FADE;
        assert_eq!(heard[at], start + 2.0 * FADE as f32, "snippet {n}");
        assert!(heard[n * GRAIN].abs() < start / FADE as f32 + 1.0);
    }
    assert_eq!(t.position(), 48_000 + 2 * 4 * GRAIN as u64);
    assert!(!t.is_playing());

    t.set_shuttle(0.0);
    assert!(hear(&mut p, 512, 512).iter().all(|&x| x == 0.0));
}

#[test]
fn winding_back_plays_backwards_and_stops_at_the_start() {
    let (mut p, _h, t) = setup();
    t.seek(10_000);
    t.set_shuttle(-1.0);
    let heard = hear(&mut p, 2 * GRAIN, 512);
    let at = GRAIN + FADE;
    assert_eq!(heard[at] - heard[at + 1], 1.0, "{}", heard[at]);
    assert!(heard[at] < 10_000.0 && heard[at] > 10_000.0 - GRAIN as f32);
    hear(&mut p, 10 * GRAIN, 512);
    assert_eq!(t.position(), 0);
    assert!(hear(&mut p, GRAIN, 512).iter().all(|&x| x == 0.0));
}

#[test]
fn scrubbing_sounds_the_way_there_and_is_silent_on_arrival() {
    let (mut p, _h, t) = setup();
    t.seek(5_000);
    t.set_scrub(Some(5_000));
    assert!(hear(&mut p, 3 * GRAIN, 256).iter().all(|&x| x == 0.0));
    t.set_scrub(Some(5_000 + 3 * GRAIN as u64));
    let heard = hear(&mut p, 8 * GRAIN, 256);
    assert!(heard.iter().any(|&x| x > 5_000.0));
    assert!(heard[6 * GRAIN..].iter().all(|&x| x == 0.0), "arrived");
    assert_eq!(t.position(), 5_000 + 3 * GRAIN as u64);

    // Letting go, playback carries on from there.
    t.set_scrub(None);
    t.play();
    assert_eq!(hear(&mut p, 4, 4)[0], (5_000 + 3 * GRAIN) as f32);
}

#[test]
fn nothing_is_allocated_on_the_audio_thread() {
    let (mut p, _h, t) = setup();
    let mut buf = vec![0.0f32; 1024 * 2];
    t.play();
    p.process(&mut buf);
    let n = mm_testing::count_allocations(|| {
        for (speed, shuttle, scrub) in [
            (0.25, 0.0, None),
            (4.0, 0.0, None),
            (1.0, -8.0, None),
            (1.0, 8.0, None),
            (1.0, 0.0, Some(20_000)),
            (1.0, 0.0, None),
        ] {
            t.set_speed(speed);
            t.set_shuttle(shuttle);
            t.set_scrub(scrub);
            for _ in 0..50 {
                p.process(&mut buf);
            }
        }
    });
    assert_eq!(n, 0);
    assert!(mm_testing::count_allocations(|| drop(vec![1u8])) > 0);
}

/// A follower's trim is changed every callback: the sound carries on through
/// every change, at 1 too.
#[test]
fn a_following_trim_moves_the_playhead_smoothly() {
    let (mut p, _h, t) = setup();
    t.seek(1000);
    t.play();
    let mut heard = hear(&mut p, 512, 512);
    for rate in [1.0, 1.02, 1.0, 0.98, 1.0] {
        t.set_follow(Some(rate));
        heard.extend(hear(&mut p, 512, 512));
    }
    // No frame is skipped or repeated: each step is about one frame.
    for (i, pair) in heard.windows(2).enumerate() {
        let step = pair[1] - pair[0];
        assert!((0.97..1.03).contains(&step), "{i}: {step}");
    }
    let played: f64 = 512.0 * (2.0 + 1.02 + 1.0 + 0.98 + 1.0);
    assert!((t.position() as f64 - 1000.0 - played).abs() <= 1.0);
    // Out of range is held at the limit, and `None` ends it.
    t.set_follow(Some(3.0));
    assert_eq!(t.follow(), Some(1.0 + mm_engine::MAX_TRIM));
    t.set_follow(None);
    assert_eq!(t.follow(), None);
}
