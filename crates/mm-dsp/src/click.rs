//! The metronome click: a short decaying sine.

/// How long a click lasts, in seconds.
pub const CLICK_SECS: f32 = 0.03;

/// Sample `n` frames after a click starts, or 0.0 once it has finished (or
/// before it starts). `accent` is the higher, louder click used for the first
/// beat of a bar. A pure function, so clicks do not depend on block size.
#[inline]
pub fn click_sample(n: f64, accent: bool, sample_rate: f32) -> f32 {
    let t = (n / sample_rate as f64) as f32;
    if !(0.0..CLICK_SECS).contains(&t) {
        return 0.0;
    }
    let (freq, level) = if accent { (1760.0, 0.6) } else { (1320.0, 0.4) };
    let envelope = 1.0 - t / CLICK_SECS;
    (std::f32::consts::TAU * freq * t).sin() * envelope * envelope * level
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_is_short_bounded_and_accents_are_louder() {
        let sr = 48_000.0;
        let peak = |accent| {
            (0..1440)
                .map(|n| click_sample(n as f64, accent, sr).abs())
                .fold(0.0f32, f32::max)
        };
        assert!(peak(false) > 0.2 && peak(true) > peak(false) && peak(true) <= 1.0);
        assert_eq!(click_sample(-1.0, false, sr), 0.0);
        assert_eq!(click_sample(1440.0, false, sr), 0.0);
    }
}
