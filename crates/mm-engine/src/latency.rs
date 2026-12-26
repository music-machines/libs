//! Finding the round trip through outboard gear: play a sweep out of the
//! device, record what comes back and see how late it is.

/// The test signal at `sample_rate`: 50 ms swept from 200 Hz up to 8 kHz (or
/// what the rate allows), at -12 dBFS, faded at both ends.
pub fn sweep(sample_rate: u32) -> Vec<f32> {
    let rate = f64::from(sample_rate);
    let len = (rate * 0.05) as usize;
    let (from, to) = (200.0f64, (rate * 0.4).min(8_000.0));
    let fade = (len / 10).max(1);
    let mut phase = 0.0f64;
    (0..len)
        .map(|i| {
            let t = i as f64 / len as f64;
            phase += std::f64::consts::TAU * from * (to / from).powf(t) / rate;
            let edge = (i.min(len - 1 - i) as f64 / fade as f64).min(1.0);
            (phase.sin() * edge * 0.25) as f32
        })
        .collect()
}

/// How closely a return must match what was sent, 0 to 1.
const LIKENESS: f64 = 0.5;

/// The frames by which `heard` is behind `sent`, or `None` if `sent` is not in
/// it: nothing came back, or only noise. A return of either polarity counts.
pub fn find_delay(sent: &[f32], heard: &[f32]) -> Option<usize> {
    let energy = |s: &[f32]| s.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>();
    let reference = energy(sent);
    if sent.is_empty() || heard.len() < sent.len() || reference == 0.0 {
        return None;
    }
    let mut under = energy(&heard[..sent.len()]);
    let mut best = (0.0f64, 0);
    for delay in 0..=heard.len() - sent.len() {
        let window = &heard[delay..delay + sent.len()];
        if delay > 0 {
            under +=
                f64::from(window[sent.len() - 1]).powi(2) - f64::from(heard[delay - 1]).powi(2);
        }
        // Too faint to be it (-60 dB below what was sent).
        if under < reference * 1e-6 {
            continue;
        }
        let dot: f64 = sent
            .iter()
            .zip(window)
            .map(|(a, b)| f64::from(*a) * f64::from(*b))
            .sum();
        let likeness = dot.abs() / (reference * under).sqrt();
        if likeness > best.0 {
            best = (likeness, delay);
        }
    }
    (best.0 >= LIKENESS).then_some(best.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn returned(sent: &[f32], delay: usize, gain: f32) -> Vec<f32> {
        let mut heard = vec![0.0; 6_000];
        // A little noise, the same every run.
        let mut seed = 1u32;
        for s in &mut heard {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            *s = (seed >> 16) as f32 / 65_536.0 * 0.002 - 0.001;
        }
        for (i, s) in sent.iter().enumerate() {
            heard[delay + i] += s * gain;
        }
        heard
    }

    #[test]
    fn a_return_is_found_to_the_frame_quieter_or_inverted() {
        let sent = sweep(48_000);
        assert_eq!(sent.len(), 2_400);
        assert_eq!(find_delay(&sent, &returned(&sent, 0, 1.0)), Some(0));
        assert_eq!(find_delay(&sent, &returned(&sent, 517, 0.1)), Some(517));
        assert_eq!(
            find_delay(&sent, &returned(&sent, 3_000, -0.7)),
            Some(3_000)
        );
    }

    #[test]
    fn silence_and_noise_are_no_return() {
        let sent = sweep(48_000);
        assert_eq!(find_delay(&sent, &vec![0.0; 6_000]), None);
        assert_eq!(find_delay(&sent, &returned(&sent, 100, 0.0)), None);
        assert_eq!(find_delay(&sent, &sent[..100]), None);
    }
}
