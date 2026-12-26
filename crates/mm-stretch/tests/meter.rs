//! Downbeats and meters found in made-up music: a kick on the one, a snare on
//! the others and a chord that changes with the bar.

use mm_stretch::downbeats;

const RATE: u32 = 44_100;
/// Seconds to a beat.
const BEAT: f64 = 0.5;
/// Roots of the chords the bars go through.
const ROOTS: [f64; 4] = [220.0, 174.61, 261.63, 196.0];

/// `bars` as the beats in each, after `pickup` beats of the bar before. Returns
/// the audio, the frame of each beat and which of them are downbeats.
fn song(pickup: usize, bars: &[usize]) -> (Vec<f32>, Vec<usize>, Vec<bool>) {
    let mut places = Vec::new();
    // The pickup is the end of a bar of four.
    for i in 0..pickup {
        places.push((3, 4 - pickup + i, 4));
    }
    for (bar, &len) in bars.iter().enumerate() {
        places.extend((0..len).map(|at| (bar, at, len)));
    }
    let step = (BEAT * f64::from(RATE)) as usize;
    let mut audio = vec![0.0f32; step * (places.len() + 1)];
    let mut seed = 9u32;
    let mut beats = Vec::new();
    for (k, &(bar, at, len)) in places.iter().enumerate() {
        let start = k * step;
        beats.push(start);
        let root = ROOTS[bar % ROOTS.len()];
        for i in 0..step {
            let t = i as f64 / f64::from(RATE);
            let chord: f64 = [1.0, 1.2599, 1.4983]
                .iter()
                .map(|r| (std::f64::consts::TAU * root * r * t).sin())
                .sum();
            audio[start + i] += (0.08 * chord) as f32;
        }
        let strong = at == 0 || (len == 4 && at == 2);
        for i in 0..step / 2 {
            let t = i as f64 / f64::from(RATE);
            if strong {
                let level = if at == 0 { 0.6 } else { 0.4 };
                audio[start + i] +=
                    (level * (std::f64::consts::TAU * 60.0 * t).sin() * (-t / 0.08).exp()) as f32;
            } else {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let noise = f64::from(seed) / f64::from(u32::MAX) * 2.0 - 1.0;
                audio[start + i] += (0.25 * noise * (-t / 0.04).exp()) as f32;
            }
        }
    }
    let downs = places.iter().map(|&(_, at, _)| at == 0).collect();
    (audio, beats, downs)
}

fn found(audio: &[f32], beats: &[usize]) -> Vec<bool> {
    downbeats(&[audio], RATE, beats, &mut |_| true).unwrap()
}

#[test]
fn four_to_the_bar_after_a_pickup() {
    for pickup in [0, 1, 3] {
        let (audio, beats, downs) = song(pickup, &[4; 8]);
        assert_eq!(found(&audio, &beats), downs, "pickup {pickup}");
    }
}

#[test]
fn three_and_five_to_the_bar() {
    for len in [3, 5] {
        let (audio, beats, downs) = song(0, &[len; 8]);
        assert_eq!(found(&audio, &beats), downs, "{len} to the bar");
    }
}

#[test]
fn a_change_of_meter_is_followed() {
    let (audio, beats, downs) = song(0, &[4, 4, 4, 4, 3, 3, 3, 3, 3, 4, 4, 4, 4]);
    assert_eq!(found(&audio, &beats), downs);
}

#[test]
fn even_clicks_have_no_downbeats() {
    let step = RATE as usize / 2;
    let mut audio = vec![0.0f32; step * 17];
    let beats: Vec<usize> = (0..16).map(|k| k * step).collect();
    for &at in &beats {
        for i in 0..1000 {
            audio[at + i] = (i as f32 * 0.9).sin() * (-(i as f32) / 200.0).exp() * 0.5;
        }
    }
    assert_eq!(found(&audio, &beats), vec![false; 16]);
    assert_eq!(found(&audio, &beats[..4]), vec![false; 4]);
}
