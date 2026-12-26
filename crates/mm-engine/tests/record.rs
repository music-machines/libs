//! Records generated signals through the real ring buffer and writer thread,
//! with the input callback driven directly instead of by a device.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use mm_dsp::Sine;
use mm_engine::live::Transport;
use mm_engine::{InputProcessor, RecordChannels, Recorder, RecorderConfig, StartAt};
use mm_graph::GraphBuilder;
use mm_media::AssetStore;
use mm_testdir::TestDir;

const RATE: u32 = 48_000;

fn temp_dir(name: &str) -> TestDir {
    TestDir::new(&format!("mm-engine-{name}"))
}

fn read_wav(path: &Path) -> (hound::WavSpec, Vec<f32>) {
    let mut r = hound::WavReader::open(path).unwrap();
    let spec = r.spec();
    (spec, r.samples::<f32>().map(Result::unwrap).collect())
}

/// Interleaved frames whose value encodes the frame index: channel `c` of frame
/// `i` is `(i + 1) * (c + 1)`, so any slip of one frame is visible.
fn ramp(first: usize, frames: usize, channels: usize) -> Vec<f32> {
    (first..first + frames)
        .flat_map(|i| (0..channels).map(move |c| ((i + 1) * (c + 1)) as f32))
        .collect()
}

/// `Recorder::stop` waits for the next input callback, so keep one running
/// while it does, as a real device would.
fn stop(rec: &mut Recorder, input: &mut InputProcessor) -> mm_engine::Take {
    std::thread::scope(|s| {
        let h = s.spawn(|| rec.stop().unwrap());
        while !h.is_finished() {
            input.process(&[]); // an empty callback still acknowledges the stop
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        h.join().unwrap()
    })
}

fn feed(p: &mut InputProcessor, signal: &[f32], channels: usize, block: usize) {
    for chunk in signal.chunks(block * channels) {
        p.process(chunk);
    }
}

#[test]
fn loopback_records_a_tone_exactly() {
    let dir = temp_dir("tone");
    let (mut rec, mut input) = Recorder::new(RecorderConfig::new(&dir), RATE, 1).unwrap();
    let mut osc = Sine::new(440.0, RATE as f32);
    let tone: Vec<f32> = (0..RATE).map(|_| osc.tick() * 0.5).collect();

    input.process(&tone[..64]); // before recording: not captured
    rec.start(StartAt::Now).unwrap();
    // Uneven block sizes, as real devices produce.
    let mut pos = 64;
    for n in [256, 100, 512, 1].iter().cycle() {
        if pos >= tone.len() {
            break;
        }
        let end = (pos + n).min(tone.len());
        input.process(&tone[pos..end]);
        pos = end;
    }
    let take = stop(&mut rec, &mut input);

    assert_eq!(take.frames, (tone.len() - 64) as u64);
    assert_eq!(take.start_frame, 64);
    assert_eq!(take.dropped_frames, 0);
    assert_eq!((take.channels, take.sample_rate), (1, RATE));
    let (spec, got) = read_wav(&take.path);
    assert_eq!(spec.channels, 1);
    assert_eq!(got, tone[64..]);
}

#[test]
fn punch_in_is_sample_accurate_inside_a_block() {
    let dir = temp_dir("punch");
    let (mut rec, mut input) = Recorder::new(RecorderConfig::new(&dir), RATE, 1).unwrap();
    rec.start(StartAt::Frame(250)).unwrap();
    feed(&mut input, &ramp(0, 1000, 1), 1, 100);
    assert!(rec.is_recording());
    let take = stop(&mut rec, &mut input);
    assert_eq!(take.start_frame, 250);
    assert_eq!(take.frames, 750);
    let (_, got) = read_wav(&take.path);
    assert_eq!(got[0], 251.0); // frame index 250
    assert_eq!(got, ramp(250, 750, 1));
}

#[test]
fn punch_in_uses_the_transport_timeline() {
    let dir = temp_dir("transport");
    let transport = Arc::new(Transport::new());
    let mut cfg = RecorderConfig::new(&dir);
    cfg.transport = Some(transport.clone());
    let (mut rec, mut input) = Recorder::new(cfg, RATE, 1).unwrap();

    rec.start(StartAt::Frame(1_000)).unwrap();
    transport.seek(0);
    input.process(&ramp(0, 100, 1));
    assert!(!rec.is_recording(), "timeline has not reached the punch-in");
    transport.seek(960);
    input.process(&ramp(0, 100, 1)); // frames 960..1060, punch-in at 1000
    let take = stop(&mut rec, &mut input);
    assert_eq!(take.start_frame, 1_000);
    assert_eq!(take.frames, 60);
    let (_, got) = read_wav(&take.path);
    assert_eq!(got, ramp(40, 60, 1));
}

#[test]
fn late_punch_in_starts_immediately_and_reports_it() {
    let dir = temp_dir("late");
    let (mut rec, mut input) = Recorder::new(RecorderConfig::new(&dir), RATE, 1).unwrap();
    input.process(&ramp(0, 500, 1));
    rec.start(StartAt::Frame(100)).unwrap();
    input.process(&ramp(500, 100, 1));
    let take = stop(&mut rec, &mut input);
    assert_eq!(take.start_frame, 500);
    assert_eq!(take.frames, 100);
}

#[test]
fn channel_selection_and_mixing() {
    let dir = temp_dir("channels");

    // Four-channel interface: auto picks the first two.
    let (mut rec, mut input) = Recorder::new(RecorderConfig::new(&dir), RATE, 4).unwrap();
    assert_eq!(rec.channels(), RecordChannels::Stereo(0, 1));
    rec.start(StartAt::Now).unwrap();
    feed(&mut input, &ramp(0, 300, 4), 4, 128);
    let take = stop(&mut rec, &mut input);
    let (spec, got) = read_wav(&take.path);
    assert_eq!(spec.channels, 2);
    let want: Vec<f32> = ramp(0, 300, 4)
        .chunks(4)
        .flat_map(|f| [f[0], f[1]])
        .collect();
    assert_eq!(got, want);

    // Mono recording of the third channel of that interface.
    let mut cfg = RecorderConfig::new(&dir);
    cfg.channels = Some(RecordChannels::Mono(2));
    let (mut rec, mut input) = Recorder::new(cfg, RATE, 4).unwrap();
    rec.start(StartAt::Now).unwrap();
    feed(&mut input, &ramp(0, 10, 4), 4, 4);
    let (_, got) = read_wav(&stop(&mut rec, &mut input).path);
    assert_eq!(
        got,
        (0..10).map(|i| ((i + 1) * 3) as f32).collect::<Vec<_>>()
    );

    // A mono microphone recorded as stereo is duplicated onto both sides.
    let mut cfg = RecorderConfig::new(&dir);
    cfg.channels = Some(RecordChannels::Stereo(0, 0));
    let (mut rec, mut input) = Recorder::new(cfg, RATE, 1).unwrap();
    rec.start(StartAt::Now).unwrap();
    input.process(&[0.25, -0.5]);
    let (spec, got) = read_wav(&stop(&mut rec, &mut input).path);
    assert_eq!(spec.channels, 2);
    assert_eq!(got, [0.25, 0.25, -0.5, -0.5]);

    // Channels the device does not have are rejected up front.
    let mut cfg = RecorderConfig::new(&dir);
    cfg.channels = Some(RecordChannels::Stereo(0, 1));
    assert!(Recorder::new(cfg, RATE, 1).is_err());
}

#[test]
fn dropped_frames_are_counted_and_replaced_by_silence() {
    let dir = temp_dir("drops");
    let mut cfg = RecorderConfig::new(&dir);
    cfg.ring_seconds = 0.05; // 2400 frames
    let (mut rec, mut input) = Recorder::new(cfg, RATE, 1).unwrap();
    let stats = rec.stats();

    rec.start(StartAt::Now).unwrap();
    input.process(&ramp(0, 1000, 1));
    input.process(&ramp(1000, 5000, 1)); // can never fit: dropped
    input.process(&ramp(6000, 1000, 1));
    assert_eq!(stats.dropped_frames.load(Ordering::Relaxed), 5000);
    assert_eq!(stats.dropped_blocks.load(Ordering::Relaxed), 1);
    let take = stop(&mut rec, &mut input);

    assert_eq!(take.dropped_frames, 5000);
    assert_eq!(take.frames, 7000);
    let (_, got) = read_wav(&take.path);
    assert_eq!(got.len(), 7000);
    assert_eq!(got[..1000], ramp(0, 1000, 1)[..]);
    assert!(got[1000..6000].iter().all(|&s| s == 0.0));
    assert_eq!(got[6000..], ramp(6000, 1000, 1)[..]);
}

#[test]
fn a_drop_at_the_end_still_counts() {
    let dir = temp_dir("tail-drop");
    let mut cfg = RecorderConfig::new(&dir);
    cfg.ring_seconds = 0.05;
    let (mut rec, mut input) = Recorder::new(cfg, RATE, 1).unwrap();
    rec.start(StartAt::Now).unwrap();
    input.process(&ramp(0, 500, 1));
    input.process(&ramp(500, 4000, 1));
    let take = stop(&mut rec, &mut input);
    assert_eq!((take.frames, take.dropped_frames), (4500, 4000));
    assert_eq!(read_wav(&take.path).1.len(), 4500);
}

#[test]
fn takes_are_stored_as_assets_and_can_repeat() {
    let dir = temp_dir("store");
    let store = Arc::new(AssetStore::open(dir.join("assets")).unwrap());
    let mut cfg = RecorderConfig::new(dir.join("takes"));
    cfg.store = Some(store.clone());
    let (mut rec, mut input) = Recorder::new(cfg, RATE, 1).unwrap();

    let mut ids = Vec::new();
    for _ in 0..2 {
        rec.start(StartAt::Now).unwrap();
        input.process(&ramp(0, 200, 1));
        let take = stop(&mut rec, &mut input);
        let id = take.asset.clone().unwrap();
        assert!(store.contains(&id));
        assert_eq!(take.path, store.path(&id));
        assert_eq!(read_wav(&take.path).1, ramp(0, 200, 1));
        ids.push(id);
    }
    // Identical audio is stored once, and no loose take files are left over.
    assert_eq!(ids[0], ids[1]);
    assert_eq!(std::fs::read_dir(dir.join("takes")).unwrap().count(), 0);
}

#[test]
fn start_stop_state_rules() {
    let dir = temp_dir("state");
    let (mut rec, mut input) = Recorder::new(RecorderConfig::new(&dir), RATE, 1).unwrap();
    assert!(rec.stop().is_err(), "nothing to stop");
    rec.start(StartAt::Now).unwrap();
    assert!(rec.start(StartAt::Now).is_err(), "already recording");
    assert!(rec.is_active());
    // Cancelled before the first callback: an empty, valid file.
    let take = stop(&mut rec, &mut input);
    assert_eq!(take.frames, 0);
    assert_eq!(read_wav(&take.path).1.len(), 0);
    assert!(!rec.is_active());

    input.process(&ramp(0, 10, 1)); // idle callbacks capture nothing
    rec.start(StartAt::Now).unwrap();
    input.process(&ramp(0, 10, 1));
    assert_eq!(stop(&mut rec, &mut input).frames, 10);
}

#[test]
fn monitoring_can_be_switched_on_and_off() {
    let dir = temp_dir("monitor");
    let (mut rec, mut input) = Recorder::new(RecorderConfig::new(&dir), RATE, 2).unwrap();
    let mut tap = rec.take_monitor_tap().unwrap();
    assert!(rec.take_monitor_tap().is_none());
    assert!(!rec.monitor());

    let block: Vec<f32> = (0..8).flat_map(|i| [i as f32, -(i as f32)]).collect();
    let mut out = [0.0f32; 16];

    input.process(&block); // off: nothing reaches the tap
    tap.mix_into(&mut out, 2);
    assert!(out.iter().all(|&s| s == 0.0));

    rec.set_monitor(true);
    input.process(&block);
    tap.mix_into(&mut out, 2);
    assert_eq!(out.to_vec(), block);

    // It adds to what is already in the buffer, and folds to mono for mono outputs.
    input.process(&block);
    let mut mono = [1.0f32; 8];
    tap.mix_into(&mut mono, 1);
    assert!(mono.iter().all(|&s| s == 1.0)); // (l + r) / 2 == 0

    rec.set_monitor(false);
    input.process(&block);
    out.fill(0.0);
    tap.mix_into(&mut out, 2);
    assert!(out.iter().all(|&s| s == 0.0));
}

#[test]
fn monitor_overrun_is_reported_when_nobody_listens() {
    let dir = temp_dir("monitor-drop");
    let mut cfg = RecorderConfig::new(&dir);
    cfg.monitor = true;
    let (rec, mut input) = Recorder::new(cfg, RATE, 1).unwrap();
    for _ in 0..100 {
        input.process(&[0.1; 1024]);
    }
    assert!(rec.stats().monitor_dropped_frames.load(Ordering::Relaxed) > 0);
}

#[test]
fn stats_and_peak_meter() {
    let dir = temp_dir("stats");
    let (rec, mut input) = Recorder::new(RecorderConfig::new(&dir), RATE, 1).unwrap();
    let stats = rec.stats();
    input.process(&[0.1, -0.7, 0.3]);
    input.process(&[0.2; 5]);
    assert_eq!(stats.callbacks.load(Ordering::Relaxed), 2);
    assert_eq!(stats.frames.load(Ordering::Relaxed), 8);
    assert_eq!(stats.take_peak(), 0.7);
    assert_eq!(stats.take_peak(), 0.0);
}

/// Sample `f` of device channel `c`, different for every pair.
fn marked(c: usize, f: usize) -> f32 {
    (c as f32 + 1.0) * 0.1 + f as f32 * 1e-6
}

fn feed_marked(p: &mut mm_engine::InputProcessor, channels: usize, from: usize, frames: usize) {
    let block: Vec<f32> = (0..frames * channels)
        .map(|i| marked(i % channels, from + i / channels))
        .collect();
    p.process(&block);
}

fn samples(path: &std::path::Path) -> Vec<f32> {
    hound::WavReader::open(path)
        .unwrap()
        .samples::<f32>()
        .map(|s| s.unwrap())
        .collect()
}

#[test]
fn several_tracks_are_cut_from_the_same_frames() {
    use mm_engine::{RecordChannels::*, Recorder, RecorderConfig, StartAt};
    let dir = mm_testdir::TestDir::new("multitrack");
    let (mut rec, mut input) = Recorder::new(RecorderConfig::new(dir.path()), 48_000, 6).unwrap();
    let tracks = [Mono(4), Stereo(1, 2), Mono(2), Stereo(0, 0)];
    rec.start_tracks(StartAt::Frame(1000), &tracks).unwrap();
    let mut at = 0;
    for _ in 0..40 {
        feed_marked(&mut input, 6, at, 173);
        at += 173;
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let takes = std::thread::scope(|s| {
        let stop = s.spawn(move || rec.stop_tracks().unwrap());
        while !stop.is_finished() {
            input.process(&[]);
            std::thread::yield_now();
        }
        stop.join().unwrap()
    });
    assert_eq!(takes.len(), 4);
    let frames = at - 1000;
    for (take, want) in takes.iter().zip([vec![4], vec![1, 2], vec![2], vec![0, 0]]) {
        assert_eq!(take.start_frame, 1000);
        assert_eq!(take.frames, frames as u64);
        let expected: Vec<f32> = (1000..at)
            .flat_map(|f| want.iter().map(move |&c| marked(c, f)))
            .collect();
        assert_eq!(samples(&take.path), expected);
    }
}

#[test]
fn a_ring_that_wraps_inside_a_frame_keeps_the_channels_apart() {
    use mm_engine::{RecordChannels::*, Recorder, RecorderConfig, StartAt};
    let dir = mm_testdir::TestDir::new("multitrack-wrap");
    let mut cfg = RecorderConfig::new(dir.path());
    cfg.ring_seconds = 0.05;
    // Four channels' worth of ring holding three-channel frames.
    let (mut rec, mut input) = Recorder::new(cfg, 2_000, 4).unwrap();
    rec.start_tracks(StartAt::Now, &[Mono(0), Mono(1), Mono(3)])
        .unwrap();
    let mut at = 0;
    for _ in 0..60 {
        feed_marked(&mut input, 4, at, 37);
        at += 37;
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    let takes = std::thread::scope(|s| {
        let stop = s.spawn(move || rec.stop_tracks().unwrap());
        while !stop.is_finished() {
            input.process(&[]);
            std::thread::yield_now();
        }
        stop.join().unwrap()
    });
    for (take, c) in takes.iter().zip([0, 1, 3]) {
        let got = samples(&take.path);
        assert_eq!(got.len(), at);
        // Dropped stretches are silent; everything else is where it belongs.
        let mut heard = 0;
        for (f, &s) in got.iter().enumerate() {
            if s != 0.0 {
                assert_eq!(s, marked(c, f));
                heard += 1;
            }
        }
        assert_eq!(heard as u64, at as u64 - take.dropped_frames);
    }
}

#[test]
fn a_channel_the_device_lacks_is_refused() {
    use mm_engine::{RecordChannels::*, Recorder, RecorderConfig, StartAt};
    let dir = mm_testdir::TestDir::new("multitrack-missing");
    let (mut rec, _input) = Recorder::new(RecorderConfig::new(dir.path()), 48_000, 2).unwrap();
    let err = rec
        .start_tracks(StartAt::Now, &[Mono(0), Mono(2)])
        .unwrap_err();
    assert!(err.to_string().contains("channel 3"), "{err}");
    assert!(!rec.is_active());
}

#[test]
fn monitoring_mixes_the_chosen_inputs_and_meters_are_per_channel() {
    use mm_engine::{MonitorSource, RecordChannels::*, Recorder, RecorderConfig};
    let dir = mm_testdir::TestDir::new("monitor-mix");
    let (mut rec, mut input) = Recorder::new(RecorderConfig::new(dir.path()), 48_000, 4).unwrap();
    let mut tap = rec.take_monitor_tap().unwrap();
    rec.set_monitor(true);
    rec.set_monitor_mix(&[
        MonitorSource {
            channels: Mono(2),
            left: 0.5,
            right: 0.25,
        },
        MonitorSource {
            channels: Stereo(0, 1),
            left: 1.0,
            right: 1.0,
        },
    ]);
    input.process(&[0.1, 0.2, 0.4, 0.8]);
    let mut out = [0.0f32; 2];
    tap.mix_into(&mut out, 2);
    assert!((out[0] - (0.1 + 0.2)).abs() < 1e-6, "{out:?}");
    assert!((out[1] - (0.2 + 0.1)).abs() < 1e-6, "{out:?}");
    let stats = rec.stats();
    assert_eq!(stats.take_channel_peak(3), 0.8);
    assert_eq!(stats.take_channel_peak(3), 0.0);
    assert_eq!(stats.take_channel_peak(2), 0.4);
}

#[test]
fn a_capture_is_the_latest_run_of_what_played_by() {
    let dir = temp_dir("capture");
    let (mut player, mut graph, transport) =
        mm_engine::live::channel(RATE, 2, Arc::new(mm_engine::Stats::default()));
    // A graph is needed for the playhead to move.
    let mut g = mm_graph::GraphBuilder::new();
    let n = g.add(mm_graph::Bus);
    graph.publish(g.compile(n, 256).unwrap());

    let mut cfg = RecorderConfig::new(&dir);
    cfg.transport = Some(transport.clone());
    cfg.capture_seconds = 600.0 / RATE as f32;
    let (mut rec, mut input) = Recorder::new(cfg, RATE, 3).unwrap();
    rec.set_capture(&[0, 2]);
    let mut fed = 0;
    let mut out = vec![0.0f32; 200 * 2];
    let mut run = |input: &mut InputProcessor, blocks: usize| {
        for _ in 0..blocks {
            input.process(&ramp(fed, 200, 3));
            player.process(&mut out);
            fed += 200;
        }
    };
    let mono = [RecordChannels::Mono(2)];

    // Nothing is kept while stopped.
    run(&mut input, 2);
    assert!(rec.capture(&mono).unwrap().is_empty());

    // Two runs: only the second is taken, round its loop and no further back
    // than the time kept.
    transport.play();
    run(&mut input, 2);
    transport.pause();
    run(&mut input, 1);
    transport.seek(1_000);
    assert!(transport.set_loop(1_000, 1_300));
    transport.play();
    run(&mut input, 4);
    let takes = rec.capture(&mono).unwrap();
    let [take] = takes.as_slice() else {
        panic!("one take")
    };
    // The run's first block is read before the output has begun it, so it
    // still belongs to the run before and is left out; three remain.
    assert_eq!((take.frames, take.channels), (600, 1));
    assert_eq!(take.start_frame, 1_200);
    let (_, samples) = read_wav(&take.path);
    // The last 600 of the nine blocks fed so far.
    let want: Vec<f32> = (1_200..1_800).map(|i| ((i + 1) * 3) as f32).collect();
    assert_eq!(samples, want);

    // Taken once, it is gone.
    assert!(rec.capture(&mono).unwrap().is_empty());
    // A channel that was not kept is an error, not silence.
    run(&mut input, 2);
    assert!(rec.capture(&[RecordChannels::Mono(1)]).is_err());
    rec.forget_capture();
    assert!(rec.capture(&mono).unwrap().is_empty());
}

#[test]
fn a_feed_carries_its_channels_into_a_graph() {
    let dir = temp_dir("feed");
    let cfg = RecorderConfig::new(&dir);
    let (mut rec, mut input) = Recorder::new(cfg, 48_000, 3).unwrap();
    assert!(rec.monitor_feed(RecordChannels::Mono(3)).is_err());
    let node = rec.monitor_feed(RecordChannels::Stereo(2, 0)).unwrap();
    let mut g = GraphBuilder::new();
    let out = g.add(node);
    let mut graph = g.compile(out, 64).unwrap();
    let signal = ramp(0, 64, 3);

    // Silent while monitoring is off.
    input.process(&signal);
    assert!(graph.process(64).unwrap().l.iter().all(|&s| s == 0.0));

    rec.set_monitor(true);
    input.process(&signal);
    let buf = graph.process(64).unwrap();
    for i in 0..64 {
        assert_eq!((buf.l[i], buf.r[i]), (signal[i * 3 + 2], signal[i * 3]));
    }
    assert_eq!(graph.process(64).unwrap().l[0], 0.0, "nothing left");

    // A backlog is skipped rather than heard late.
    for block in 0..10 {
        input.process(&ramp(block * 64, 64, 3));
    }
    let newest = ramp(8 * 64, 64, 3);
    assert_eq!(graph.process(64).unwrap().l[0], newest[2]);

    // Dropping the graph ends the feed, and makes room for others.
    drop(graph);
    for _ in 0..200 {
        let node = rec.monitor_feed(RecordChannels::Mono(1)).unwrap();
        input.process(&signal);
        drop(node);
        input.process(&signal);
    }
}

#[test]
fn a_return_feed_needs_no_monitoring_and_holds_the_same_delay() {
    let dir = temp_dir("return");
    let cfg = RecorderConfig::new(&dir);
    let (mut rec, mut input) = Recorder::new(cfg, 48_000, 2).unwrap();
    assert!(rec.return_feed(RecordChannels::Mono(2)).is_err());
    let mut back = rec.return_feed(RecordChannels::Stereo(0, 1)).unwrap();
    let (mut l, mut r) = ([0.0; 64], [0.0; 64]);

    // Silent until a callback and a block are waiting.
    input.process(&ramp(0, 64, 2));
    back.read(&mut l, &mut r);
    assert!(l.iter().all(|&s| s == 0.0));
    input.process(&ramp(64, 64, 2));
    back.read(&mut l, &mut r);
    assert_eq!(l[0], ramp(0, 1, 2)[0]);
    // And from then on it stays one block behind.
    for block in 2..20 {
        input.process(&ramp(block * 64, 64, 2));
        back.read(&mut l, &mut r);
        assert_eq!(l[0], ramp((block - 1) * 64, 1, 2)[0]);
    }

    // Unread for a while: it starts again from the newest, as far behind.
    for block in 20..40 {
        input.process(&ramp(block * 64, 64, 2));
    }
    back.read(&mut l, &mut r);
    assert_eq!(l[0], ramp(38 * 64, 1, 2)[0]);
}
