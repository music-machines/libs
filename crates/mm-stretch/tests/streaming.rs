//! The block-at-a-time forms give what the in-memory ones do, however the audio
//! is cut up on the way.

use mm_stretch::{resample, resample_streaming, stretch, stretch_streaming, Read, Write};

/// Long enough for several blocks each way.
const FRAMES: usize = 250_000;

fn input() -> [Vec<f32>; 2] {
    [0.05f32, 0.013].map(|f| (0..FRAMES).map(|i| (i as f32 * f).sin() * 0.5).collect())
}

fn run(audio: &[Vec<f32>; 2], work: impl FnOnce(&mut Read, &mut Write)) -> (Vec<Vec<f32>>, usize) {
    let mut most = 0;
    let mut read = |start: usize, out: &mut [Vec<f32>]| {
        for (out, input) in out.iter_mut().zip(audio) {
            most = most.max(out.len());
            let n = out.len();
            out.copy_from_slice(&input[start..start + n]);
        }
    };
    let mut all = vec![Vec::new(), Vec::new()];
    let mut write = |block: &[&[f32]]| {
        for (all, block) in all.iter_mut().zip(block) {
            all.extend_from_slice(block);
        }
        true
    };
    work(&mut read, &mut write);
    (all, most)
}

#[test]
fn streaming_gives_what_working_in_memory_does() {
    let audio = input();
    let both: [&[f32]; 2] = [&audio[0], &audio[1]];
    for len in [100_000, FRAMES, 400_001] {
        let whole = stretch(&both, len, 48_000, &mut |_| true).unwrap();
        let (pieces, most) = run(&audio, |read, write| {
            stretch_streaming(read, FRAMES, 2, len, 48_000, write, &mut |_| true).unwrap()
        });
        assert!(pieces == whole, "stretched to {len}");
        assert!(most <= 1 << 16);
        let whole = resample(&both, len, &mut |_| true).unwrap();
        let (pieces, most) = run(&audio, |read, write| {
            resample_streaming(read, FRAMES, 2, len, write, &mut |_| true).unwrap()
        });
        assert!(pieces == whole, "resampled to {len}");
        assert!(most <= 1 << 16);
    }
}

#[test]
fn a_sink_that_refuses_stops_the_work() {
    let audio = input();
    let mut read = |start: usize, out: &mut [Vec<f32>]| {
        for (out, input) in out.iter_mut().zip(&audio) {
            let n = out.len();
            out.copy_from_slice(&input[start..start + n]);
        }
    };
    let mut refuse = |_: &[&[f32]]| false;
    assert!(resample_streaming(&mut read, FRAMES, 2, 90_000, &mut refuse, &mut |_| true).is_err());
}
