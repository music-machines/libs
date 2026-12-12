//! The monitor graph and the transport clock.

use std::sync::Arc;
use std::time::{Duration, Instant};

use mm_engine::live::{self, GraphPlayer};
use mm_engine::Stats;
use mm_graph::{Buf, Compiled, GraphBuilder, Node};

#[global_allocator]
static A: mm_testing::CountingAllocator = mm_testing::CountingAllocator;

const SR: u32 = 48_000;

/// Outputs a constant, and panics if its positions are not contiguous.
struct Level(f32, Option<u64>);

impl Node for Level {
    fn process(&mut self, _: &Buf, _: &mut Buf, _: usize) {}
    fn process_at(&mut self, position: u64, _: &Buf, out: &mut Buf, frames: usize) {
        if let Some(expected) = self.1 {
            assert_eq!(position, expected, "monitor position jumped");
        }
        self.1 = Some(position + frames as u64);
        out.l[..frames].fill(self.0);
        out.r[..frames].fill(self.0);
    }
}

fn graph(level: f32, max_block: usize) -> Compiled {
    let mut g = GraphBuilder::new();
    let n = g.add(Level(level, None));
    g.compile(n, max_block).unwrap()
}

fn step(player: &mut GraphPlayer) -> Vec<f32> {
    let mut data = vec![9.0; 256 * 2];
    player.process(&mut data);
    data
}

#[test]
fn monitor_plays_while_paused_and_is_added_while_playing() {
    let (mut player, mut handle, transport) = live::channel(SR, 2, Arc::new(Stats::default()));
    // Smaller blocks than the callback, so it has to run in pieces.
    handle.publish_monitor(graph(0.25, 100));
    assert!(step(&mut player).iter().all(|&s| s == 0.25));

    // The main graph's positions are free to jump; the monitor's are not.
    let mut g = GraphBuilder::new();
    let main = g.add(mm_graph::Gain(1.0));
    handle.publish(g.compile(main, 512).unwrap());
    transport.play();
    transport.seek(10_000);
    assert!(step(&mut player).iter().all(|&s| s == 0.25));
    transport.pause();
    assert!(step(&mut player).iter().all(|&s| s == 0.25));

    handle.publish_monitor(graph(0.0, 512));
    assert!(step(&mut player).iter().all(|&s| s == 0.0));
}

#[test]
fn swapping_the_monitor_does_not_allocate_on_the_audio_thread() {
    let (mut player, mut handle, _transport) = live::channel(SR, 2, Arc::new(Stats::default()));
    let mut data = vec![0.0; 256 * 2];
    for level in [0.1, 0.2, 0.3] {
        handle.publish_monitor(graph(level, 512));
        handle.publish(graph(level, 512));
        assert_eq!(
            mm_testing::count_allocations(|| player.process(&mut data)),
            0
        );
    }
    assert!(handle.collect() >= 1);
}

#[test]
fn the_clock_follows_the_playhead() {
    let (mut player, mut handle, transport) = live::channel(SR, 2, Arc::new(Stats::default()));
    handle.publish(graph(0.0, 512));
    assert_eq!(transport.position_at(Instant::now(), SR), None);
    transport.play();
    transport.seek(48_000);
    let before = Instant::now();
    step(&mut player);
    let after = Instant::now();
    // One buffer of latency behind the block that began at 48000.
    let at = transport.position_at(after, SR).unwrap();
    let slack = (after - before).as_micros() as i64 * SR as i64 / 1_000_000 + 2;
    assert!((at - (48_000 - 256)).abs() <= slack, "{at}");
    // A second later is a second of frames later.
    let later = transport
        .position_at(after + Duration::from_secs(1), SR)
        .unwrap();
    assert!((later - at - 48_000).abs() <= 1);

    transport.pause();
    step(&mut player);
    assert_eq!(transport.position_at(Instant::now(), SR), None);
}

#[test]
fn the_clock_counts_down_to_the_downbeat() {
    let (mut player, mut handle, transport) = live::channel(SR, 2, Arc::new(Stats::default()));
    handle.publish(graph(0.0, 512));
    transport.count_in(1, 24_000.0, 4);
    transport.play();
    step(&mut player);
    let at = transport.position_at(Instant::now(), SR).unwrap();
    assert!(at < -20_000, "{at}");
}
