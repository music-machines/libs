use std::sync::Arc;

use mm_core::AudioClip;
use mm_graph::{Compiled, GraphBuilder};
use mm_playback::{Clip, ClipPlayer, FadeCurve, FadeCurves};

#[global_allocator]
static ALLOCATOR: mm_testing::CountingAllocator = mm_testing::CountingAllocator;

/// Sample `i` of the source has the value `i + 1`, so positions are visible.
fn ramp(frames: usize) -> Arc<AudioClip> {
    let l: Vec<f32> = (0..frames).map(|i| (i + 1) as f32).collect();
    Arc::new(AudioClip {
        sample_rate: 48_000,
        r: l.clone(),
        l,
    })
}

fn graph(clips: Vec<Clip>) -> Compiled {
    let mut g = GraphBuilder::new();
    let p = g.add(ClipPlayer::new(clips));
    g.compile(p, 4096).unwrap()
}

fn clip(start: u64, len: u64, offset: u64, source: Arc<AudioClip>) -> Clip {
    Clip {
        start,
        len,
        offset,
        fade_in: 0,
        fade_out: 0,
        source,
    }
}

fn render(g: &mut Compiled, total: usize, block: usize) -> Vec<f32> {
    let mut out = Vec::new();
    while out.len() < total {
        let n = block.min(total - out.len());
        let pos = out.len() as u64;
        out.extend_from_slice(&g.process_at(pos, n).unwrap().l[..n]);
    }
    out
}

#[test]
fn places_offsets_and_sums_clips_the_same_at_any_block_size() {
    let src = ramp(2000);
    let make = || {
        graph(vec![
            clip(100, 700, 5, src.clone()),
            clip(500, 700, 0, src.clone()),
        ])
    };
    let whole = render(&mut make(), 1500, 1500);
    assert_eq!(whole[99], 0.0);
    assert_eq!(whole[100], 6.0);
    assert_eq!(whole[500], 406.0 + 1.0);
    assert_eq!(whole[800], 301.0);
    assert_eq!(whole[1200], 0.0);
    for block in [1, 63, 256, 257, 480] {
        assert_eq!(render(&mut make(), 1500, block), whole, "block {block}");
    }
}

#[test]
fn fades_ramp_from_and_to_silence() {
    let src = Arc::new(AudioClip {
        sample_rate: 48_000,
        l: vec![1.0; 100],
        r: vec![1.0; 100],
    });
    let mut c = clip(0, 100, 0, src);
    (c.fade_in, c.fade_out) = (10, 20);
    let out = render(&mut graph(vec![c]), 100, 100);
    assert_eq!(out[0], 0.0);
    assert_eq!(out[5], 0.5);
    assert_eq!(out[50], 1.0);
    assert_eq!(out[90], 0.5);
    assert_eq!(out[99], 0.05);
}

#[test]
fn curves_shape_both_fades() {
    use FadeCurve::{EqualPower, Fast, Linear, SCurve, Slow};
    for curve in [Linear, EqualPower, SCurve, Slow, Fast] {
        assert_eq!(curve.gain(0.0), 0.0, "{curve:?}");
        assert!((curve.gain(1.0) - 1.0).abs() < 1e-6, "{curve:?}");
    }
    assert_eq!((Slow.gain(0.5), Fast.gain(0.5)), (0.25, 0.75));

    let src = Arc::new(AudioClip {
        sample_rate: 48_000,
        l: vec![1.0; 100],
        r: vec![1.0; 100],
    });
    let mut c = clip(0, 100, 0, src);
    (c.fade_in, c.fade_out) = (10, 20);
    let mut g = GraphBuilder::new();
    let curves = FadeCurves {
        fade_in: Slow,
        fade_out: Fast,
    };
    let p = g.add(ClipPlayer::with_curves(vec![(c, curves)]));
    let out = render(&mut g.compile(p, 4096).unwrap(), 100, 100);
    assert_eq!((out[5], out[50], out[90]), (0.25, 1.0, 0.75));
}

#[test]
fn equal_power_crossfades_keep_the_power() {
    for i in 0..=100 {
        let x = i as f32 / 100.0;
        let (a, b) = (
            FadeCurve::EqualPower.gain(x),
            FadeCurve::EqualPower.gain(1.0 - x),
        );
        assert!((a * a + b * b - 1.0).abs() < 1e-5, "at {x}");
    }
}

#[test]
fn rendering_does_not_allocate() {
    let mut g = graph(vec![clip(0, 48_000, 0, ramp(48_000))]);
    g.process_at(0, 512).unwrap();
    assert!(mm_testing::count_allocations(|| drop(std::hint::black_box(vec![0u8; 8]))) > 0);
    let n = mm_testing::count_allocations(|| {
        for b in 0..200u64 {
            g.process_at(b * 512, 512).unwrap();
        }
    });
    assert_eq!(n, 0);
}
