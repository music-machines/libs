use mm_graph::GraphBuilder;
use mm_playback::{Metronome, MetronomeHandle, TempoSegment};

#[global_allocator]
static A: mm_testing::CountingAllocator = mm_testing::CountingAllocator;

/// 1000 frames a beat, then 500 frames a beat from frame 4000 (beat 4).
fn segments() -> Vec<TempoSegment> {
    vec![
        TempoSegment {
            start_frame: 0.0,
            start_beat: 0.0,
            frames_per_beat: 1000.0,
        },
        TempoSegment {
            start_frame: 4000.0,
            start_beat: 4.0,
            frames_per_beat: 500.0,
        },
    ]
}

fn graph(handle: MetronomeHandle) -> mm_graph::Compiled {
    let mut g = GraphBuilder::new();
    let m = g.add(Metronome::new(segments(), 4, 48_000.0, handle));
    g.compile(m, 512).unwrap()
}

/// Frames where a click starts: non-silence after silence (the first sample of
/// a sine click is zero, so it is one frame after the beat).
fn onsets(samples: &[f32]) -> Vec<usize> {
    let mut found = Vec::new();
    let mut quiet = 0;
    for (i, s) in samples.iter().enumerate() {
        if s.abs() > 1e-3 {
            if quiet >= 8 || found.is_empty() {
                found.push(i.saturating_sub(1));
            }
            quiet = 0;
        } else {
            quiet += 1;
        }
    }
    found
}

#[test]
fn beats_follow_the_tempo_map_whatever_the_block_size() {
    // Clicks are longer than these beats, so use a low sample rate to shorten them.
    let render = |block: usize| {
        let mut g = GraphBuilder::new();
        let m = g.add(Metronome::new(
            segments(),
            4,
            8_000.0,
            MetronomeHandle::new(true),
        ));
        let mut c = g.compile(m, block).unwrap();
        let mut out = Vec::new();
        while out.len() < 6000 {
            let n = block.min(6000 - out.len());
            out.extend_from_slice(&c.process_at(out.len() as u64, n).unwrap().l[..n]);
        }
        out
    };
    let a = render(64);
    assert_eq!(a, render(500));
    assert_eq!(onsets(&a), [0, 1000, 2000, 3000, 4000, 4500, 5000, 5500]);
    let peak = |at: usize| a[at..at + 200].iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!(peak(0) > peak(1000) && peak(4000) > peak(4500), "accents");
}

#[test]
fn off_is_silent_and_neither_state_allocates() {
    let handle = MetronomeHandle::new(false);
    let mut c = graph(handle.clone());
    assert!(c.process_at(0, 512).unwrap().l.iter().all(|&s| s == 0.0));
    let allocations = mm_testing::count_allocations(|| {
        for i in 0..200u64 {
            handle.set(i % 2 == 0);
            c.process_at(i * 512, 512).unwrap();
        }
    });
    assert_eq!(allocations, 0);
}
