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
    let dir = mm_testdir::TestDir::new("mm-engine-alloc");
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

        // Feeding graphs: taking a feed on, filling it, and letting it go.
        let feed = rec.monitor_feed(channels).unwrap();
        let n = count_allocations(|| (0..200).for_each(|_| input.process(&block)));
        assert_eq!(n, 0, "feeding");
        drop(feed);
        assert_eq!(count_allocations(|| input.process(&block)), 0, "ended");

        // A return from outboard gear, read as it is filled.
        let mut back = rec.return_feed(channels).unwrap();
        let (mut l, mut r) = ([0.0; 256], [0.0; 256]);
        input.process(&block);
        let n = count_allocations(|| {
            for _ in 0..200 {
                input.process(&block);
                back.read(&mut l, &mut r);
            }
        });
        assert_eq!(n, 0, "returning");
        drop(back);
        input.process(&block);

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
}

#[test]
fn a_multitrack_callback_does_not_allocate() {
    use mm_engine::MonitorSource;
    use RecordChannels::{Mono, Stereo};
    let dir = mm_testdir::TestDir::new("mm-engine-alloc-multi");
    let mut cfg = RecorderConfig::new(&dir);
    cfg.ring_seconds = 0.1;
    let (mut rec, mut input) = Recorder::new(cfg, 48_000, 8).unwrap();
    let block = vec![0.25f32; 512 * 8];
    input.process(&block);
    rec.set_monitor(true);
    let source = |channels| MonitorSource {
        channels,
        left: 0.5,
        right: 0.5,
    };
    rec.set_monitor_mix(&[source(Mono(5)), source(Stereo(0, 1))]);
    rec.start_tracks(StartAt::Now, &[Mono(7), Stereo(2, 3), Stereo(0, 1)])
        .unwrap();
    let n = count_allocations(|| (0..500).for_each(|_| input.process(&block)));
    assert_eq!(n, 0, "recording three tracks");
    let total = std::thread::scope(|s| {
        let h = s.spawn(|| rec.stop_tracks().unwrap());
        let mut total = 0;
        while !h.is_finished() {
            total += count_allocations(|| input.process(&block));
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(h.join().unwrap().len(), 3);
        total
    });
    assert_eq!(total, 0, "stopping");
}

#[test]
fn keeping_for_capture_does_not_allocate() {
    let dir = mm_testdir::TestDir::new("mm-engine-alloc-capture");
    let stats = std::sync::Arc::new(mm_engine::Stats::default());
    let (_player, _graph, transport) = mm_engine::live::channel(48_000, 2, stats);
    transport.play();
    let mut cfg = RecorderConfig::new(&dir);
    cfg.transport = Some(transport);
    let (rec, mut input) = Recorder::new(cfg, 48_000, 4).unwrap();
    rec.set_capture(&[1, 3]);
    let block = vec![0.25f32; 512 * 4];
    input.process(&block);
    // Enough to overflow the ring if the writer falls behind.
    let n = count_allocations(|| (0..500).for_each(|_| input.process(&block)));
    assert_eq!(n, 0);
}
