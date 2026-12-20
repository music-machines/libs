//! Beat tracking, checked on generated performances.

use mm_stretch::{beats, Cancelled};

const RATE: u32 = 44_100;

/// Short noise hits at `at`, in seconds, over `secs` of silence. Every fourth
/// is louder, as a downbeat is.
fn hits(at: &[f64], secs: f64) -> Vec<f32> {
    let mut seed = 9u32;
    let mut audio = vec![0.0f32; (secs * f64::from(RATE)) as usize];
    for (n, &t) in at.iter().enumerate() {
        let level = if n % 4 == 0 { 0.8 } else { 0.5 };
        let from = (t * f64::from(RATE)) as usize;
        for (i, x) in audio[from..].iter_mut().take(3000).enumerate() {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let noise = seed as f32 / u32::MAX as f32 * 2.0 - 1.0;
            *x += noise * level * (-(i as f32) / 400.0).exp();
        }
    }
    audio
}

fn find(audio: &[f32]) -> Vec<f64> {
    beats(&[audio], RATE, &mut |_| true)
        .unwrap()
        .into_iter()
        .map(|f| f as f64 / f64::from(RATE))
        .collect()
}

fn check(found: &[f64], expected: &[f64]) {
    assert_eq!(found.len(), expected.len(), "{found:?}\n{expected:?}");
    for (f, e) in found.iter().zip(expected) {
        assert!((f - e).abs() < 0.01, "{found:?}\n{expected:?}");
    }
}

#[test]
fn steady_beats_from_the_first_one_played() {
    let at: Vec<f64> = (0..24).map(|i| 0.73 + f64::from(i) * 0.6).collect();
    check(&find(&hits(&at, 16.0)), &at);
}

#[test]
fn a_performance_that_speeds_up_is_followed() {
    // From 90 to 126 beats a minute.
    let mut at = vec![0.5];
    for i in 0..47 {
        let bpm = 90.0 + 36.0 * f64::from(i) / 46.0;
        at.push(at.last().unwrap() + 60.0 / bpm);
    }
    check(&find(&hits(&at, at[47] + 1.0)), &at);
}

#[test]
fn a_short_performance_that_speeds_up_is_still_found() {
    let mut at = vec![0.8];
    for i in 0..19 {
        let bpm = 100.0 + 30.0 * f64::from(i) / 18.0;
        at.push(at.last().unwrap() + 60.0 / bpm);
    }
    check(&find(&hits(&at, at[19] + 1.0)), &at);
}

#[test]
fn a_rest_is_counted_through() {
    let all: Vec<f64> = (0..24).map(|i| 0.4 + f64::from(i) * 0.5).collect();
    let mut played = all.clone();
    played.drain(10..12);
    let found = find(&hits(&played, 13.0));
    assert_eq!(found.len(), all.len(), "{found:?}");
    for (f, e) in found.iter().zip(&all) {
        assert!((f - e).abs() < 0.05, "{found:?}");
    }
}

#[test]
fn silence_has_no_beats_and_it_can_be_stopped() {
    assert!(find(&vec![0.0; RATE as usize * 8]).is_empty());
    assert!(find(&[]).is_empty());
    let audio = hits(&[0.5, 1.0, 1.5], 8.0);
    assert_eq!(beats(&[&audio], RATE, &mut |_| false), Err(Cancelled));
}
