use mm_dsp::*;

#[global_allocator]
static A: mm_testing::CountingAllocator = mm_testing::CountingAllocator;

#[test]
fn the_counter_sees_allocations() {
    assert!(mm_testing::count_allocations(|| drop(Delay::new(10.0, 0.5, 0.5, 48_000.0))) > 0);
}

#[test]
fn delay_reverb_and_pan_do_not_allocate_while_processing() {
    let mut delay = Delay::new(250.0, 0.5, 0.5, 48_000.0);
    let mut reverb = Reverb::new(0.7, 0.3, 0.4, 48_000.0);
    let mut pan = Panner::new(0.0, 48_000.0, 10.0);
    let (mut l, mut r) = ([0.25f32; 512], [0.5f32; 512]);

    let allocations = mm_testing::count_allocations(|| {
        for block in 0..400 {
            delay.set(100.0 + block as f32, 0.6, 0.5);
            reverb.set(0.5 + (block % 5) as f32 * 0.1, 0.3, 0.4);
            pan.set_pan(if block % 2 == 0 { -0.8 } else { 0.8 });
            for i in 0..512 {
                let (a, b) = delay.tick(l[i], r[i]);
                (l[i], r[i]) = reverb.tick(a, b);
            }
            pan.process(&mut l, &mut r);
            l.fill(0.25);
            r.fill(0.5);
        }
        delay.reset();
        reverb.reset();
    });
    assert_eq!(allocations, 0);
}

#[test]
fn eq_and_limiter_do_not_allocate_even_being_built() {
    let band = EqBand {
        on: true,
        freq_hz: 1000.0,
        q: 1.0,
        gain_db: 3.0,
    };
    let allocations = mm_testing::count_allocations(|| {
        let mut eq = ChannelEq::new(&[band; EQ_BANDS], 48_000.0);
        let mut limiter = Limiter::new(6.0, -1.0, 50.0, 48_000.0);
        for i in 0..2000 {
            eq.set(
                &[EqBand {
                    on: i % 2 == 0,
                    ..band
                }; EQ_BANDS],
            );
            limiter.retune(&Limiter::new(3.0, -3.0, 80.0, 48_000.0));
            let (l, r) = eq.tick(0.5, -0.5);
            limiter.tick(l, r);
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn modulation_distortion_and_gate_do_not_allocate_while_processing() {
    let mut chorus = Chorus::new(1.0, 0.5, 0.5, 48_000.0);
    let mut flanger = Flanger::new(0.5, 0.8, 0.6, 0.5, 48_000.0);
    let mut phaser = Phaser::new(0.5, 0.8, 0.6, 0.5, 48_000.0);
    let allocations = mm_testing::count_allocations(|| {
        let mut drive = Distortion::new(DistortionKind::Soft, 12.0, -6.0, 1.0, 48_000.0);
        let mut gate = Gate::new(-30.0, 1.0, 20.0, 100.0, 60.0, 48_000.0);
        for i in 0..100_000 {
            if i % 512 == 0 {
                let x = (i % 7) as f32 / 7.0;
                chorus.set(1.0 + x, x, x);
                flanger.set(1.0 + x, x, x * 0.9, x);
                phaser.set(1.0 + x, x, x * 0.9, x);
                drive.set(DistortionKind::Fold, x * 24.0, -3.0, x);
                gate.set(-40.0 * x, 1.0, 10.0, 80.0, 60.0);
            }
            let (mut l, mut r) = chorus.tick(0.3, -0.3);
            (l, r) = flanger.tick(l, r);
            (l, r) = phaser.tick(l, r);
            (l, r) = drive.tick(l, r);
            gate.tick(l, r);
        }
        chorus.reset();
        flanger.reset();
        phaser.reset();
        drive.reset();
        gate.reset();
    });
    assert_eq!(allocations, 0);
}

#[test]
fn the_loudness_meter_does_not_allocate_while_measuring() {
    let mut meter = Loudness::new(48_000);
    let (l, r) = ([0.25f32; 512], [0.5f32; 512]);
    let allocations = mm_testing::count_allocations(|| {
        for _ in 0..400 {
            meter.process(&l, &r);
            let _ = (meter.momentary(), meter.short_term(), meter.integrated());
        }
        meter.reset();
    });
    assert_eq!(allocations, 0);
}

#[test]
fn dither_does_not_allocate_while_quantising() {
    for kind in [
        DitherKind::None,
        DitherKind::Triangular,
        DitherKind::NoiseShaped,
    ] {
        let mut d = Dither::new(kind, 16);
        let allocations = mm_testing::count_allocations(|| {
            for i in 0..100_000 {
                let x = (i as f32 * 0.01).sin() * 0.5;
                let _ = d.quantise(i & 1, x);
            }
        });
        assert_eq!(allocations, 0, "{kind:?}");
    }
}

#[test]
fn multiband_and_de_esser_do_not_allocate_while_processing_or_retuning() {
    let band = |t: f32| BandSettings {
        threshold_db: t,
        ratio: 4.0,
        attack_ms: 5.0,
        release_ms: 80.0,
        makeup_db: 1.0,
    };
    let mut m = Multiband::new(200.0, 3_000.0, &[band(-30.0); 3], 48_000.0);
    let mut d = DeEsser::new(6_000.0, -30.0, 4.0, 12.0, 48_000.0);
    let allocations = mm_testing::count_allocations(|| {
        for block in 0..400 {
            m.set(
                150.0 + block as f32,
                2_500.0 + block as f32,
                &[band(-20.0 - (block % 10) as f32); 3],
            );
            d.set(5_000.0 + block as f32, -40.0, 6.0, 18.0);
            for i in 0..512 {
                let x = ((block * 512 + i) as f32 * 0.05).sin() * 0.5;
                let (a, b) = m.tick(x, -x);
                let _ = d.tick(a, b);
            }
        }
        m.reset();
        d.reset();
    });
    assert_eq!(allocations, 0);
}

#[test]
fn convolution_does_not_allocate_while_processing_or_retuning() {
    let ir: Vec<f32> = (0..24_000)
        .map(|i| ((i * 7919) % 1000) as f32 / 1000.0 - 0.5)
        .collect();
    let mut rev = ConvolutionReverb::new(256, &ir, &ir, 0.1, 0.4, 10.0, 48_000.0);
    let mut l = vec![0.25f32; 1000];
    let mut r = vec![-0.25f32; 1000];
    let allocations = mm_testing::count_allocations(|| {
        for block in 0..200 {
            rev.set((block % 10) as f32 / 10.0, (block % 50) as f32);
            l.fill(0.25);
            r.fill(-0.25);
            rev.process(&mut l, &mut r);
        }
        rev.reset();
    });
    assert_eq!(allocations, 0);
    assert!(l.iter().all(|v| v.is_finite()));
}

#[test]
fn the_spectrum_analyser_does_not_allocate_while_analysing() {
    let mut s = Spectrum::new(48_000);
    let x: Vec<f32> = (0..512).map(|i| (i as f32 * 0.07).sin() * 0.4).collect();
    let allocations = mm_testing::count_allocations(|| {
        for _ in 0..400 {
            s.process(&x, &x);
        }
        s.reset();
    });
    assert_eq!(allocations, 0);
}
