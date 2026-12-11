//! Records generated signals through the real ring buffer and writer thread,
//! with the input callback driven directly instead of by a device.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use mm_dsp::Sine;
use mm_engine::live::Transport;
use mm_engine::{InputProcessor, RecordChannels, Recorder, RecorderConfig, StartAt};
use mm_media::AssetStore;

const RATE: u32 = 48_000;

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("mm-engine-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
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
    let _ = std::fs::remove_dir_all(&dir);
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
    let _ = std::fs::remove_dir_all(&dir);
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
    let _ = std::fs::remove_dir_all(&dir);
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
    let _ = std::fs::remove_dir_all(&dir);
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
    let _ = std::fs::remove_dir_all(&dir);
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
    let _ = std::fs::remove_dir_all(&dir);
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
    let _ = std::fs::remove_dir_all(&dir);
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
    let _ = std::fs::remove_dir_all(&dir);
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
    let _ = std::fs::remove_dir_all(&dir);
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
    let _ = std::fs::remove_dir_all(&dir);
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
    let _ = std::fs::remove_dir_all(&dir);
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
    let _ = std::fs::remove_dir_all(&dir);
}
