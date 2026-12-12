//! What comes out, measured: length, pitch, level and the phase between
//! channels.

use std::f64::consts::TAU;

use mm_stretch::{change_pitch, change_speed, change_tempo, len_at_speed, Cancelled};

const RATE: u32 = 48_000;

fn sine(hz: f64, amplitude: f64, len: usize, phase: f64) -> Vec<f32> {
    (0..len)
        .map(|i| ((TAU * hz * i as f64 / f64::from(RATE) + phase).sin() * amplitude) as f32)
        .collect()
}

/// The frequency, amplitude and phase of the sine near `near` Hz in the middle
/// of `x`, by correlating with a window over a range of frequencies.
fn measure(x: &[f32], near: f64) -> (f64, f64, f64) {
    let n = 16_384.min(x.len() / 2);
    let start = (x.len() - n) / 2;
    let at = |hz: f64| {
        let (mut re, mut im, mut total) = (0.0, 0.0, 0.0);
        for i in 0..n {
            let w = 0.5 - 0.5 * (TAU * i as f64 / n as f64).cos();
            let angle = TAU * hz * (start + i) as f64 / f64::from(RATE);
            let v = f64::from(x[start + i]) * w;
            re += v * angle.sin();
            im += v * angle.cos();
            total += w;
        }
        (2.0 * re.hypot(im) / total, im.atan2(re))
    };
    let mut best = near;
    let mut step = near * 0.01;
    for _ in 0..30 {
        best = [best - step, best, best + step]
            .into_iter()
            .max_by(|&a, &b| at(a).0.total_cmp(&at(b).0))
            .unwrap();
        step *= 0.7;
    }
    let (amplitude, phase) = at(best);
    (best, amplitude, phase)
}

fn close(seen: f64, wanted: f64, within: f64, what: &str) {
    assert!(
        (seen - wanted).abs() <= wanted.abs() * within,
        "{what}: {seen}, not {wanted}"
    );
}

#[test]
fn tempo_changes_the_length_and_keeps_pitch_and_level() {
    for tempo in [0.5, 0.8, 1.25, 2.0] {
        for hz in [110.0, 1000.0, 5000.0] {
            let input = sine(hz, 0.5, 96_000, 0.3);
            let out = change_tempo(&[&input], tempo, RATE, &mut |_| true).unwrap();
            assert_eq!(out[0].len(), len_at_speed(96_000, tempo));
            let (f, a, _) = measure(&out[0], hz);
            close(f, hz, 0.001, &format!("pitch at tempo {tempo}"));
            close(a, 0.5, 0.05, &format!("level of {hz} Hz at tempo {tempo}"));
        }
    }
}

#[test]
fn several_partials_keep_their_places_and_levels() {
    let partials = [(220.0, 0.3), (330.0, 0.2), (1760.0, 0.1)];
    let mut input = vec![0.0; 96_000];
    for (hz, a) in partials {
        for (x, s) in input.iter_mut().zip(sine(hz, a, 96_000, 0.0)) {
            *x += s;
        }
    }
    let out = change_tempo(&[&input], 0.7, RATE, &mut |_| true).unwrap();
    for (hz, a) in partials {
        let (f, seen, _) = measure(&out[0], hz);
        close(f, hz, 0.001, "pitch");
        close(seen, a, 0.08, &format!("level of {hz} Hz"));
    }
}

#[test]
fn pitch_moves_by_semitones_and_the_length_stays() {
    for semitones in [-12.0, -5.0, 3.0, 12.0] {
        let input = sine(440.0, 0.5, 96_000, 0.0);
        let out = change_pitch(&[&input], semitones, RATE, &mut |_| true).unwrap();
        assert_eq!(out[0].len(), 96_000);
        let wanted = 440.0 * 2f64.powf(semitones / 12.0);
        let (f, a, _) = measure(&out[0], wanted);
        close(f, wanted, 0.001, &format!("{semitones} semitones"));
        close(a, 0.5, 0.05, "level");
    }
}

#[test]
fn speed_changes_both_like_a_tape_without_aliasing() {
    let input = sine(1000.0, 0.5, 96_000, 0.0);
    for speed in [0.5, 1.5, 2.0] {
        let out = change_speed(&[&input], speed, &mut |_| true).unwrap();
        assert_eq!(out[0].len(), len_at_speed(96_000, speed));
        let (f, a, _) = measure(&out[0], 1000.0 * speed);
        close(f, 1000.0 * speed, 0.001, "pitch");
        close(a, 0.5, 0.01, "level");
    }
    // 15 kHz at twice the speed would be 30 kHz: gone, not folded to 18 kHz.
    let high = sine(15_000.0, 0.5, 96_000, 0.0);
    let out = change_speed(&[&high], 2.0, &mut |_| true).unwrap();
    let loudest = out[0][1000..47_000]
        .iter()
        .fold(0.0f32, |m, v| m.max(v.abs()));
    assert!(loudest < 0.005, "aliased at {loudest}");
}

#[test]
fn channels_keep_their_phase_to_each_other() {
    let left = sine(700.0, 0.5, 96_000, 0.0);
    let right = sine(700.0, 0.25, 96_000, 1.0);
    let out = change_tempo(&[&left, &right], 1.3, RATE, &mut |_| true).unwrap();
    let (l, r) = (measure(&out[0], 700.0), measure(&out[1], 700.0));
    let apart = (r.2 - l.2).rem_euclid(TAU);
    assert!((apart - 1.0).abs() < 0.02, "{apart}");
    close(r.1, 0.25, 0.05, "right level");

    // Opposite channels, whose sum is silence, are stretched all the same.
    let opposite: Vec<f32> = left.iter().map(|v| -v).collect();
    let out = change_tempo(&[&left, &opposite], 0.75, RATE, &mut |_| true).unwrap();
    close(measure(&out[0], 700.0).1, 0.5, 0.05, "level");
    assert!(out[0]
        .iter()
        .zip(&out[1])
        .all(|(a, b)| (a + b).abs() < 1e-4));
}

#[test]
fn no_change_is_no_change_and_silence_stays_silent() {
    let input = sine(440.0, 0.5, 10_000, 0.0);
    let same = change_tempo(&[&input], 1.0, RATE, &mut |_| true).unwrap();
    assert_eq!(same[0], input);
    let silent = change_tempo(&[&vec![0.0; 10_000]], 0.5, RATE, &mut |_| true).unwrap();
    assert!(silent[0].iter().all(|&v| v == 0.0));
    assert_eq!(silent[0].len(), 20_000);
    // Shorter than a window, and nothing at all.
    let short = change_tempo(&[&input[..100]], 2.0, RATE, &mut |_| true).unwrap();
    assert_eq!(short[0].len(), 50);
    assert!(short[0].iter().all(|v| v.is_finite()));
    let empty: [&[f32]; 1] = [&[]];
    assert!(change_pitch(&empty, 3.0, RATE, &mut |_| true).unwrap()[0].is_empty());
}

#[test]
fn progress_rises_and_stopping_fails() {
    let input = sine(440.0, 0.5, 200_000, 0.0);
    let mut seen = Vec::new();
    change_pitch(&[&input], 2.0, RATE, &mut |p| {
        seen.push(p);
        true
    })
    .unwrap();
    assert!(seen.len() > 5);
    assert!(seen.windows(2).all(|w| w[0] <= w[1] + 1e-6), "{seen:?}");
    assert!((seen.last().unwrap() - 1.0).abs() < 1e-6);
    for stop_at in [0.0, 0.3, 0.8] {
        let stopped = change_pitch(&[&input], 2.0, RATE, &mut |p| p < stop_at);
        assert_eq!(stopped, Err(Cancelled));
    }
}
