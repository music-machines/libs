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
