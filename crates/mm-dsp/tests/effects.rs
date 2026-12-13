use mm_dsp::{ChannelEq, EqBand, Limiter, Sine, EQ_BANDS};

const SR: f32 = 48_000.0;

fn flat() -> [EqBand; EQ_BANDS] {
    [30.0, 100.0, 500.0, 2000.0, 8000.0, 16_000.0].map(|freq_hz| EqBand {
        on: false,
        freq_hz,
        q: 0.707,
        gain_db: 0.0,
    })
}

/// The gain in dB a sine at `freq` comes out with, once settled.
fn measured(eq: &mut ChannelEq, freq: f32) -> f32 {
    eq.reset();
    let mut osc = Sine::new(freq, SR);
    let mut peak = 0.0f32;
    for i in 0..48_000 {
        let y = eq.tick(osc.tick(), 0.0).0;
        if i >= 24_000 {
            peak = peak.max(y.abs());
        }
    }
    20.0 * peak.log10()
}

#[test]
fn eq_bands_shape_the_sound_and_the_response_says_how() {
    let mut bands = flat();
    let mut eq = ChannelEq::new(&bands, SR);
    assert_eq!(eq.tick(0.5, -0.5), (0.5, -0.5), "all bands off");

    bands[0].on = true; // high-pass at 30 Hz
    bands[2] = EqBand {
        on: true,
        freq_hz: 500.0,
        q: 1.0,
        gain_db: 9.0,
    };
    bands[5] = EqBand {
        on: true,
        freq_hz: 4000.0,
        ..bands[5]
    };
    eq.set(&bands);
    for freq in [40.0, 500.0, 1000.0, 8000.0] {
        let (heard, drawn) = (measured(&mut eq, freq), eq.response_db(freq));
        assert!((heard - drawn).abs() < 0.2, "{freq} Hz: {heard} {drawn}");
    }
    assert!((eq.response_db(500.0) - 9.0).abs() < 0.1);
    assert!(eq.response_db(10.0) < -15.0);
    assert!(eq.response_db(16_000.0) < -15.0);
}

#[test]
fn limiter_never_passes_the_ceiling_and_leaves_quiet_audio_alone() {
    let ceiling = 10f32.powf(-6.0 / 20.0);
    let mut limiter = Limiter::new(12.0, -6.0, 50.0, SR);
    let mut osc = Sine::new(220.0, SR);
    let mut peak = 0.0f32;
    for i in 0..48_000 {
        let loud = if i % 7000 == 0 { 3.0 } else { 0.8 };
        let x = osc.tick() * loud;
        let (l, r) = limiter.tick(x, -x);
        peak = peak.max(l.abs()).max(r.abs());
    }
    assert!(peak <= ceiling && peak > 0.99 * ceiling, "{peak}");

    let mut quiet = Limiter::new(0.0, -6.0, 50.0, SR);
    assert_eq!(quiet.tick(0.25, -0.1), (0.25, -0.1));
    // It lets go again after a loud sample.
    quiet.tick(4.0, 0.0);
    assert!(quiet.tick(0.25, 0.25).0 < 0.05);
    for _ in 0..48_000 {
        quiet.tick(0.0, 0.0);
    }
    assert!((quiet.tick(0.25, 0.25).0 - 0.25).abs() < 1e-4);
}
