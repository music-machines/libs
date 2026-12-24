//! The VST3 test plugins in a real host process. No audio device or window is
//! involved.

mod common;

use std::time::Duration;

use common::*;
use mm_plugin::{
    find_plugin_files, scan_files, Config, ParamInfo, Plugin, PluginEvent, PluginProcessor, Status,
    Transport,
};
use mm_plugin_test::{
    DELAY_FRAMES, GUI_GAIN, GUI_REFUSED_PARENT, GUI_SIZE, GUI_WIDTH, VST3_CLOCK, VST3_DELAY,
    VST3_GAIN, VST3_KEY, VST3_LATE, VST3_MULTI, VST3_PORTS, VST3_SINE, VST3_TRANSPOSE,
};
use mm_testdir::TestDir;

struct Bundle {
    dir: TestDir,
    path: std::path::PathBuf,
}

impl Bundle {
    fn new(test: &str) -> Self {
        let dir = TestDir::new(&format!("mm-vst3-{test}"));
        // A space and a dot, as some bundle names have.
        let path = mm_plugin_test::vst3_bundle(&dir, "test plugins 1.0.vst3").unwrap();
        Self { dir, path }
    }

    fn load(&self, id: &str, config: &Config) -> Plugin {
        Plugin::load(&host(), &self.path, id, config).unwrap()
    }
}

fn param(plugin: &Plugin, name: &str) -> ParamInfo {
    let params = plugin.params().unwrap();
    params.into_iter().find(|p| p.name == name).unwrap()
}

fn set(plugin: &Plugin, name: &str, value: f64) {
    plugin.set_param(param(plugin, name).id, value).unwrap();
}

/// Process one block of a constant and return the left output.
fn run(processor: &PluginProcessor, level: f32) -> Vec<f32> {
    block(processor, level)
}

fn note(on: bool, key: u8) -> PluginEvent {
    let (channel, velocity) = (0, 127);
    if on {
        PluginEvent::NoteOn {
            channel,
            key,
            velocity,
        }
    } else {
        PluginEvent::NoteOff {
            channel,
            key,
            velocity,
        }
    }
}

/// Rising zero crossings, to tell pitches apart.
fn cycles(out: &[f32]) -> usize {
    out.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count()
}

#[test]
fn bundles_are_found_and_scanned() {
    let bundle = Bundle::new("scan");
    let broken = bundle.dir.join("broken.vst3");
    std::fs::create_dir_all(broken.join("Contents")).unwrap();
    std::fs::create_dir(bundle.dir.join("empty.vst3")).unwrap();

    let files = find_plugin_files(&[bundle.dir.to_path_buf()]);
    assert_eq!(files, [broken.clone(), bundle.path.clone()]);
    let report = scan_files(&host(), &files, Duration::from_secs(5));
    assert_eq!(report.failures.len(), 1, "{:?}", report.failures);
    // It says why, not only that it failed.
    assert!(
        report.failures[0].1.contains("no code for this machine"),
        "{:?}",
        report.failures
    );
    let ids: Vec<_> = report.plugins.iter().map(|p| &p.descriptor.id).collect();
    assert_eq!(
        ids,
        [
            VST3_GAIN,
            VST3_SINE,
            VST3_DELAY,
            VST3_LATE,
            VST3_CLOCK,
            VST3_KEY,
            VST3_PORTS,
            VST3_MULTI,
            VST3_TRANSPOSE
        ]
    );
    let gain = &report.plugins[0].descriptor;
    assert_eq!(
        (
            gain.name.as_str(),
            gain.vendor.as_str(),
            gain.version.as_str()
        ),
        ("Test Gain", "music-machines", "1.0")
    );
    assert!(!gain.is_instrument());
    assert!(report.plugins[1].descriptor.is_instrument());
}

#[test]
fn loading_errors_are_reported() {
    let bundle = Bundle::new("errors");
    let config = Config::offline(RATE, BLOCK);
    let missing = Plugin::load(&host(), &bundle.path, "00", &config);
    assert!(missing.err().unwrap().to_string().contains("no plugin"));
}

#[test]
fn a_separate_controller_is_connected_and_parameters_reach_the_audio() {
    let bundle = Bundle::new("gain");
    let plugin = bundle.load(VST3_GAIN, &Config::offline(RATE, BLOCK));
    let info = plugin.info();
    assert_eq!((info.audio_inputs, info.audio_outputs), (2, 2));
    assert!(!info.note_input);
    // The message its processor sent through the host arrived.
    assert_eq!(param(&plugin, "Heard").value, 1.0);
    assert!(param(&plugin, "Heard").readonly);

    let gain = param(&plugin, "Gain");
    assert_eq!(
        (gain.min, gain.max, gain.value, gain.stepped),
        (0.0, 1.0, 0.5, false)
    );
    assert_eq!(gain.text, "1.00 x");
    let fault = param(&plugin, "Fault");
    assert_eq!(
        (fault.max, fault.stepped, fault.automatable),
        (2.0, true, true)
    );

    let processor = plugin.processor();
    assert!(all(&run(&processor, 0.5), 0.5));
    set(&plugin, "Gain", 0.25);
    assert_eq!(param(&plugin, "Gain").text, "0.50 x");
    assert!(all(&run(&processor, 0.5), 0.25));

    // A change in a block, on its frame.
    processor.push_event(
        100,
        PluginEvent::Param {
            id: gain.id,
            value: 1.0,
        },
    );
    let out = run(&processor, 0.5);
    assert!(
        all(&out[..100], 0.25) && all(&out[100..], 1.0),
        "{:?}",
        &out[98..102]
    );
    // The controller hears of it, and the state saved says so.
    assert_eq!(param(&plugin, "Gain").value, 1.0);
}

#[test]
fn state_round_trips_into_a_second_instance() {
    let bundle = Bundle::new("state");
    let config = Config::offline(RATE, BLOCK);
    let first = bundle.load(VST3_GAIN, &config);
    // With no audio running: the processor, whose state is saved, must still
    // hear of it.
    set(&first, "Gain", 0.125);
    let state = first.save_state().unwrap();
    let second = bundle.load(VST3_GAIN, &config);
    second.load_state(&state).unwrap();
    assert_eq!(param(&second, "Gain").value, 0.125);
    assert!(all(&run(&second.processor(), 0.5), 0.125));
    assert!(second.load_state(b"nonsense").is_err());
}

#[test]
fn instruments_play_notes_and_midi_moves_the_mapped_parameters() {
    let bundle = Bundle::new("sine");
    let plugin = bundle.load(VST3_SINE, &Config::offline(RATE, BLOCK));
    let info = plugin.info();
    assert_eq!((info.audio_inputs, info.audio_outputs), (0, 2));
    assert!(info.note_input);
    // Pitch bend's parameter is not a setting.
    let names: Vec<_> = plugin
        .params()
        .unwrap()
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(names, ["Volume"]);

    let processor = plugin.processor();
    let play = |processor: &PluginProcessor| {
        let mut out = Vec::new();
        for _ in 0..40 {
            out.extend(run(processor, 0.0));
        }
        out
    };
    processor.push_event(0, note(true, 69));
    let a = play(&processor);
    let peak = |x: &[f32]| x.iter().fold(0.0f32, |p, s| p.max(s.abs()));
    assert!((peak(&a) - 0.25).abs() < 0.01, "{}", peak(&a));
    // Controller 7 is the volume.
    processor.push_event(0, PluginEvent::Midi([0xb0, 7, 64]));
    let quiet = play(&processor);
    assert!((peak(&quiet) - 0.126).abs() < 0.01, "{}", peak(&quiet));
    assert!((param(&plugin, "Volume").value - 64.0 / 127.0).abs() < 1e-9);
    // Bent all the way up, two semitones.
    processor.push_event(0, PluginEvent::Midi([0xe0, 0x7f, 0x7f]));
    let bent = play(&processor);
    let ratio = cycles(&bent) as f64 / cycles(&a) as f64;
    assert!((ratio - 1.122).abs() < 0.03, "{ratio}");
    processor.push_event(0, PluginEvent::AllNotesOff);
    let off = play(&processor);
    assert!(all(&off[BLOCK..], 0.0));
}

#[test]
fn latency_and_tail_are_reported_also_when_found_late() {
    let bundle = Bundle::new("latency");
    let config = Config::offline(RATE, BLOCK);
    let delay = bundle.load(VST3_DELAY, &config);
    assert_eq!(delay.info().latency, DELAY_FRAMES as u32);
    assert_eq!(delay.info().tail, DELAY_FRAMES as u32);
    assert_eq!(delay.latency(), DELAY_FRAMES);

    let late = bundle.load(VST3_LATE, &config);
    assert_eq!(late.latency(), DELAY_FRAMES);
    set(&late, "Delay", 199.0);
    late.settle().unwrap();
    assert_eq!(late.latency(), 200);
    let processor = late.processor();
    let mut out = run(&processor, 1.0);
    out.extend(run(&processor, 1.0));
    assert!(all(&out[..200], 0.0) && all(&out[200..], 1.0));
}

#[test]
fn the_transport_reaches_the_plugin() {
    let bundle = Bundle::new("clock");
    let plugin = bundle.load(VST3_CLOCK, &Config::offline(RATE, BLOCK));
    let processor = plugin.processor();
    let mut at = Transport {
        playing: true,
        tempo: 90.0,
        beats: 6.0,
        seconds: 4.0,
        numerator: 4,
        denominator: 4,
        bar: None,
    };
    let (mut l, mut r) = (vec![0.0; BLOCK], vec![0.0; BLOCK]);
    let input = vec![0.0; BLOCK];
    processor.push_transport(0, &at);
    processor.process(&input, &input, &mut l, &mut r);
    assert!((l[0] - 0.09).abs() < 1e-6 && (r[0] - 0.006).abs() < 1e-6);
    // Carried on from there.
    processor.process(&input, &input, &mut l, &mut r);
    let beats = 6.0 + BLOCK as f64 / RATE * 1.5;
    assert!((f64::from(r[0]) - beats / 1000.0).abs() < 1e-7, "{}", r[0]);
    at.playing = false;
    processor.push_transport(0, &at);
    processor.process(&input, &input, &mut l, &mut r);
    assert!((l[0] + 0.09).abs() < 1e-6);
}

#[test]
fn a_sidechain_and_many_outputs() {
    let bundle = Bundle::new("ports");
    let config = Config::offline(RATE, BLOCK);
    let key = bundle.load(VST3_KEY, &config);
    assert_eq!(key.info().sidechain_inputs, 2);
    let processor = key.processor();
    let (input, side) = (vec![0.5; BLOCK], vec![0.25; BLOCK]);
    let (mut l, mut r) = (vec![0.0; BLOCK], vec![0.0; BLOCK]);
    processor.process_keyed(&input, &input, &side, &side, &mut l, &mut r);
    assert!(all(&l, 0.75) && all(&r, 0.75));
    assert!(all(&run(&processor, 0.5), 0.5));

    let ports = bundle.load(VST3_PORTS, &config);
    assert!(all(&run(&ports.processor(), 0.5), 0.5));
}

#[test]
fn extra_outputs_and_the_notes_a_plugin_sends() {
    let bundle = Bundle::new("multi");
    let config = Config::offline(RATE, BLOCK);
    outputs_are_separate(&bundle.load(VST3_MULTI, &config), 3);
    notes_come_out(&bundle.load(VST3_TRANSPOSE, &config));
}

#[test]
fn crashes_and_hangs_bypass_the_plugin() {
    let bundle = Bundle::new("faults");
    for (fault, status) in [(1.0, Status::Crashed), (2.0, Status::Hung)] {
        let mut config = Config::realtime(RATE, BLOCK);
        config.hang_timeout = Duration::from_millis(500);
        config.request_timeout = Duration::from_millis(500);
        let plugin = bundle.load(VST3_GAIN, &config);
        let processor = plugin.processor();
        let id = param(&plugin, "Fault").id;
        processor.push_event(0, PluginEvent::Param { id, value: fault });
        wait_status(&processor, status);
        // The dry signal, delayed as before.
        pump_until(&processor, |out| all(out, 0.5));
        assert!(plugin.params().is_err());
    }
}

/// The view here is the test plugin's pretence of one: nothing is shown, and
/// the parent is only a number.
#[test]
fn a_view_is_embedded_resized_heard_and_closed() {
    let bundle = Bundle::new("gui");
    let plugin = bundle.load(VST3_GAIN, &Config::offline(RATE, BLOCK));
    assert!(plugin.info().gui);
    assert!(plugin.resize_gui(10, 10).is_err(), "not open yet");
    let processor = plugin.processor();

    let size = plugin.open_gui(4242).unwrap();
    assert_eq!((size.width, size.height), GUI_SIZE);
    assert!(size.resizable);
    // The timer and descriptor ran: the view asks for a width that depends on
    // its parent, and has moved the gain.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let asked = loop {
        if let Some(asked) = plugin.poll_gui().unwrap().resize {
            break asked;
        }
        assert!(std::time::Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(asked.width, GUI_WIDTH + 42);
    assert!(run(&processor, 1.0).iter().all(|&s| s == GUI_GAIN as f32));
    assert_eq!(param(&plugin, "Gain").value, GUI_GAIN / 2.0);

    let size = plugin.resize_gui(457, 300).unwrap();
    assert_eq!((size.width, size.height), (450, 300));
    plugin.close_gui().unwrap();
    assert!(!plugin.poll_gui().unwrap().open);
    assert!(plugin.open_gui(GUI_REFUSED_PARENT).is_err());
    plugin.open_gui(7).unwrap();
    plugin.close_gui().unwrap();

    let none = bundle.load(VST3_SINE, &Config::offline(RATE, BLOCK));
    assert!(none.open_gui(1).is_err());
}
