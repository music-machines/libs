//! The Complex mode and the slice options, on made-up material. The dense mix
//! is compared with the same music synthesised at the new length, which is
//! what a perfect stretch would give.

use mm_stretch::{onsets, warp_mode, warp_sliced, Mode, SliceOptions};
use rustfft::num_complex::Complex;
use rustfft::FftPlanner;

const RATE: u32 = 44_100;

/// Held chords of close notes with their harmonics, and drum hits, `stretch`
/// times as long as `secs`: the pitches and the hits' own shape stay, only when
/// they happen moves.
fn mix(secs: f64, stretch: f64) -> (Vec<f32>, Vec<usize>) {
    let rate = f64::from(RATE);
    let mut audio = vec![0.0f32; (secs * stretch * rate) as usize];
    let notes = [110.0, 130.81, 146.83, 164.81, 196.0, 220.0, 246.94, 293.66];
    for (i, x) in audio.iter_mut().enumerate() {
        let t = i as f64 / rate;
        for (n, f) in notes.iter().enumerate() {
            for h in 1..6 {
                let phase = (n * 7 + h * 3) as f64;
                *x += ((std::f64::consts::TAU * f * h as f64 * t + phase).sin() * 0.02 / h as f64)
                    as f32;
            }
        }
    }
    let mut hits = Vec::new();
    let mut k = 0;
    loop {
        let at = ((0.25 + 0.5 * k as f64) * stretch * rate).round() as usize;
        if at + 4000 >= audio.len() {
            break;
        }
        let mut seed = 17u32 + k as u32;
        for i in 0..3000 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let noise = seed as f32 / u32::MAX as f32 * 2.0 - 1.0;
            audio[at + i] += noise * 0.5 * (-(i as f32) / 350.0).exp();
        }
        hits.push(at);
        k += 1;
    }
    (audio, hits)
}

/// How different two spectra are, in decibels, over windows clear of hits.
fn spectral_distance(a: &[f32], b: &[f32], hits: &[usize]) -> f64 {
    let size = 8192;
    let fft = FftPlanner::<f32>::new().plan_fft_forward(size);
    let spectrum = |x: &[f32]| -> Vec<f64> {
        let mut buffer: Vec<Complex<f32>> = x
            .iter()
            .enumerate()
            .map(|(i, &v)| {
                let w = 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / size as f32).cos();
                Complex::new(v * w, 0.0)
            })
            .collect();
        fft.process(&mut buffer);
        // Up to 1.5 kHz, where the notes are; floored 60 dB under a full note.
        buffer[..size * 1500 / RATE as usize]
            .iter()
            .map(|c| 20.0 * (f64::from(c.norm()) + 0.04).log10())
            .collect()
    };
    let (mut total, mut count) = (0.0, 0);
    let mut at = size;
    while at + 2 * size < a.len().min(b.len()) {
        if hits.iter().all(|&h| h + 6000 < at || h > at + size) {
            let (x, y) = (spectrum(&a[at..at + size]), spectrum(&b[at..at + size]));
            total += x.iter().zip(&y).map(|(p, q)| (p - q).abs()).sum::<f64>() / x.len() as f64;
            count += 1;
        }
        at += 2000;
    }
    total / f64::from(count.max(1))
}

/// How far the level jumps at each hit: the first 3 ms against the 10 ms before.
fn attack(x: &[f32], hits: &[usize]) -> f64 {
    let rms =
        |p: &[f32]| (p.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / p.len() as f64).sqrt();
    let jumps: f64 = hits
        .iter()
        .skip(1)
        .map(|&h| rms(&x[h..h + 132]) / rms(&x[h - 441..h]))
        .sum();
    jumps / (hits.len() - 1) as f64
}

#[test]
fn complex_keeps_a_dense_mix_closer_than_polyphonic_does() {
    for stretch in [1.3, 0.8] {
        let (input, _) = mix(5.0, 1.0);
        let (ideal, hits) = mix(5.0, stretch);
        let render = |mode| {
            warp_mode(
                mode,
                &[&input],
                &[],
                &[],
                &[],
                ideal.len(),
                RATE,
                &mut |_| true,
            )
            .unwrap()
            .remove(0)
        };
        let (plain, complex) = (render(Mode::Polyphonic), render(Mode::Complex));
        assert_eq!(complex.len(), ideal.len());
        let d = |x: &[f32]| spectral_distance(x, &ideal, &hits);
        let (dp, dc) = (d(&plain), d(&complex));
        let (ap, ac, ai) = (
            attack(&plain, &hits),
            attack(&complex, &hits),
            attack(&ideal, &hits),
        );
        println!(
            "x{stretch}: distance {dp:.2} -> {dc:.2} dB, attack {ap:.2} -> {ac:.2} of {ai:.2}"
        );
        assert!(dc < dp * 0.5, "x{stretch}: {dc} against {dp}");
        // Nearer the ideal attack than the phase vocoder's.
        assert!((ac - ai).abs() < (ap - ai).abs() * 0.5, "x{stretch}: {ac}");
        // Every hit is still there, and where it belongs.
        let found = onsets(&[&complex], RATE, &mut |_| true).unwrap();
        for &h in &hits {
            assert!(
                found.iter().any(|o| o.frame.abs_diff(h) < 900),
                "x{stretch}: no hit at {h}"
            );
        }
    }
}

#[test]
fn complex_with_nothing_moved_is_the_input() {
    let (input, _) = mix(2.0, 1.0);
    let out = warp_mode(
        Mode::Complex,
        &[&input],
        &[(30_000, 30_000)],
        &[],
        &[],
        input.len(),
        RATE,
        &mut |_| true,
    )
    .unwrap();
    assert_eq!(out[0], input);
}

/// Two held tones a second apart, stretched to twice as long.
fn sliced(mode: Mode, options: SliceOptions) -> Vec<f32> {
    let rate = RATE as usize;
    let input: Vec<f32> = (0..rate * 2)
        .map(|i| (i as f32 * 0.05).sin() * 0.5)
        .collect();
    warp_sliced(
        mode,
        &options,
        &[&input],
        &[],
        &[],
        &[rate],
        rate * 4,
        RATE,
        &mut |_| true,
    )
    .unwrap()
    .remove(0)
}

fn level(x: &[f32], from: f64, to: f64) -> f32 {
    let part = &x[(from * f64::from(RATE)) as usize..(to * f64::from(RATE)) as usize];
    (part.iter().map(|v| v * v).sum::<f32>() / part.len() as f32).sqrt()
}

#[test]
fn slices_are_shortened_filled_and_let_die_away() {
    let plain = SliceOptions::default();
    // Each slice is a second long with two seconds of room.
    let out = sliced(Mode::Slicing, plain);
    assert!(level(&out, 0.1, 0.9) > 0.3 && level(&out, 1.1, 1.9) < 0.001);
    let out = sliced(
        Mode::Slicing,
        SliceOptions {
            length: 0.5,
            ..plain
        },
    );
    assert!(level(&out, 0.1, 0.45) > 0.3 && level(&out, 0.55, 1.9) < 0.001);
    let out = sliced(
        Mode::Slicing,
        SliceOptions {
            fill: true,
            ..plain
        },
    );
    assert!(level(&out, 1.1, 1.9) > 0.2, "the gap is filled");
    let out = sliced(
        Mode::Rhythmic,
        SliceOptions {
            decay: 1.0,
            ..plain
        },
    );
    let (early, late) = (level(&out, 0.1, 0.3), level(&out, 1.7, 1.9));
    assert!(early > 0.3 && late < early * 0.25, "{early} {late}");
    // The next slice starts afresh.
    assert!(level(&out, 2.05, 2.25) > 0.3);
    let out = sliced(
        Mode::Slicing,
        SliceOptions {
            anchors_only: true,
            ..plain
        },
    );
    assert!(level(&out, 1.1, 1.9) > 0.3, "one slice of two seconds");
}
