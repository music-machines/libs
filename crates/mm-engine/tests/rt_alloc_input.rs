//! Fails if the input callback allocates or frees memory, in any state.

use mm_engine::{RecordChannels, Recorder, RecorderConfig, StartAt};
use mm_testing::{count_allocations, CountingAllocator};

#[global_allocator]
static A: CountingAllocator = CountingAllocator;

#[test]
fn counter_detects_allocation() {
    // Guards against the harness silently measuring nothing.
    assert!(count_allocations(|| drop(std::hint::black_box(vec![1u8; 64]))) > 0);
}

#[test]
fn input_callback_does_not_allocate() {
    let dir = std::env::temp_dir().join(format!("mm-engine-alloc-{}", std::process::id()));
    for (device_channels, channels) in [
        (1, RecordChannels::Mono(0)),
        (2, RecordChannels::Stereo(0, 1)),
        (4, RecordChannels::Stereo(2, 3)),
    ] {
        let mut cfg = RecorderConfig::new(&dir);
        cfg.channels = Some(channels);
        cfg.ring_seconds = 0.1; // small, so the loop below also overflows it
        let (mut rec, mut input) = Recorder::new(cfg, 48_000, device_channels).unwrap();
        let block = vec![0.25f32; 512 * device_channels as usize];
        input.process(&block); // warm up

        // Idle, metering only.
        assert_eq!(count_allocations(|| input.process(&block)), 0, "idle");

        // Monitoring on (monitor ring fills and then overflows).
        rec.set_monitor(true);
        let n = count_allocations(|| (0..200).for_each(|_| input.process(&block)));
        assert_eq!(n, 0, "monitoring");

        // Armed for a punch-in far in the future.
        rec.start(StartAt::Frame(u64::MAX / 2)).unwrap();
        assert_eq!(count_allocations(|| input.process(&block)), 0, "armed");
        rec.stop().unwrap();

        // Recording, including the start, drops (ring overflow) and stop handshake.
        rec.start(StartAt::Now).unwrap();
        let n = count_allocations(|| (0..500).for_each(|_| input.process(&block)));
        assert_eq!(n, 0, "recording");
        assert!(
            rec.stats()
                .dropped_frames
                .load(std::sync::atomic::Ordering::Relaxed)
                > 0
        );

        // Stop request is acknowledged inside the callback.
        let stopper = std::thread::scope(|s| {
            let h = s.spawn(|| rec.stop().unwrap());
            let mut total = 0;
            while !h.is_finished() {
                total += count_allocations(|| input.process(&block));
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            (h.join().unwrap(), total)
        });
        assert_eq!(stopper.1, 0, "stopping");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
