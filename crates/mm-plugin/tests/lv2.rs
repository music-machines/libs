//! The LV2 test plugins in a real host process. No audio device or window is
//! involved.

mod common;

use std::time::Duration;

use common::*;
use mm_plugin::{
    find_plugin_files, scan_files, Config, Plugin, PluginEvent, PluginProcessor, Status, Transport,
};
use mm_plugin_test::{
    GUI_CLOSING_PARENT, GUI_GAIN, GUI_REFUSED_PARENT, GUI_SIZE, GUI_WIDTH, LV2_CLOCK, LV2_DELAY,
    LV2_GAIN, LV2_MULTI, LV2_SIDECHAIN, LV2_SINE, LV2_TRANSPOSE, LV2_WORKER,
};
use mm_testdir::TestDir;

struct Bundle {
    dir: TestDir,
    path: std::path::PathBuf,
}

impl Bundle {
    fn new(test: &str) -> Self {
        let dir = TestDir::new(&format!("mm-lv2-{test}"));
        // A space, as some bundle folders have.
        let path = mm_plugin_test::lv2_bundle(&dir, "test plugins.lv2").unwrap();
        Self { dir, path }
    }

    fn load(&self, uri: &str, config: &Config) -> Plugin {
        Plugin::load(&host(), &self.path, uri, config).unwrap()
    }
}

fn param(plugin: &Plugin, name: &str) -> mm_plugin::ParamInfo {
    let params = plugin.params().unwrap();
    params.into_iter().find(|p| p.name == name).unwrap()
}

fn set(plugin: &Plugin, name: &str, value: f64) {
    plugin.set_param(param(plugin, name).id, value).unwrap();
}

#[test]
fn bundles_are_found_and_scanned() {
    let bundle = Bundle::new("scan");
    let broken = bundle.dir.join("broken.lv2");
    std::fs::create_dir(&broken).unwrap();
    std::fs::write(broken.join("manifest.ttl"), "this is not turtle").unwrap();
    std::fs::create_dir(bundle.dir.join("empty.lv2")).unwrap();

    let files = find_plugin_files(&[bundle.dir.to_path_buf()]);
    assert_eq!(files, [broken.clone(), bundle.path.clone()]);
    let report = scan_files(&host(), &files, Duration::from_secs(5));
    assert_eq!(report.failures.len(), 1, "{:?}", report.failures);
    let ids: Vec<_> = report.plugins.iter().map(|p| &p.descriptor.id).collect();
    assert_eq!(
        ids,
        [
            LV2_CLOCK,
            LV2_DELAY,
            LV2_GAIN,
            LV2_MULTI,
            LV2_SIDECHAIN,
            LV2_SINE,
            LV2_TRANSPOSE,
            LV2_WORKER
        ]
    );
    let gain = &report.plugins[2].descriptor;
    assert_eq!(
        (gain.name.as_str(), gain.version.as_str()),
        ("Test Gain", "1.0")
    );
    assert!(!gain.is_instrument());
    assert!(report.plugins[5].descriptor.is_instrument());
    assert!(report.plugins[6].descriptor.is_note_effect());
    assert!(!gain.is_note_effect());
}

#[test]
fn extra_outputs_and_the_notes_a_plugin_sends() {
    let bundle = Bundle::new("multi");
    let config = Config::offline(RATE, BLOCK);
    outputs_are_separate(&bundle.load(LV2_MULTI, &config), 1);
    notes_come_out(&bundle.load(LV2_TRANSPOSE, &config));
}

#[test]
fn loading_errors_are_reported() {
    let bundle = Bundle::new("errors");
    let config = Config::offline(RATE, BLOCK);
    let missing = Plugin::load(&host(), &bundle.path, "urn:none", &config);
    assert!(missing.err().unwrap().to_string().contains("no plugin"));
    let ttl = bundle.path.join("plugins.ttl");
    let needs = std::fs::read_to_string(&ttl).unwrap().replace(
        "lv2:requiredFeature urid:map",
        "lv2:requiredFeature <urn:odd>",
    );
    std::fs::write(&ttl, needs).unwrap();
    let odd = Plugin::load(&host(), &bundle.path, LV2_GAIN, &config);
    assert!(odd.err().unwrap().to_string().contains("urn:odd"));
}

#[test]
fn parameters_are_described_and_change_on_their_frame() {
    let bundle = Bundle::new("params");
    let plugin = bundle.load(LV2_GAIN, &Config::offline(RATE, BLOCK));
    let info = plugin.info();
    assert_eq!((info.audio_inputs, info.audio_outputs), (2, 2));
    assert!(!info.note_input && info.sidechain_inputs == 0);
    let gain = param(&plugin, "Gain");
    assert_eq!((gain.min, gain.max, gain.value), (0.0, 2.0, 1.0));
    assert!(gain.automatable && !gain.stepped);
    let divide = param(&plugin, "Divide");
    assert_eq!((divide.stepped, divide.text.as_str()), (true, "Off"));

    set(&plugin, "Divide", 2.0);
    assert_eq!(param(&plugin, "Divide").text, "Half");
    let processor = plugin.processor();
    assert!(all(&block(&processor, 1.0), 0.5));
    for (frame, value) in [(100, 0.0), (200, 2.0)] {
        processor.push_event(frame, PluginEvent::Param { id: gain.id, value });
    }
    let out = block(&processor, 1.0);
    assert!(all(&out[..100], 0.5));
    assert!(all(&out[100..200], 0.0));
    assert!(all(&out[200..], 1.0));
    assert_eq!(param(&plugin, "Gain").value, 2.0);
}

#[test]
fn a_realtime_stream_is_one_block_late_and_survives_a_crash() {
    let bundle = Bundle::new("crash");
    let plugin = bundle.load(LV2_GAIN, &Config::realtime(RATE, BLOCK));
    let processor = plugin.processor();
    assert_eq!(processor.latency(), BLOCK);
    set(&plugin, "Gain", 0.5);
    pump_until(&processor, |out| all(out, 0.25));
    let fault = param(&plugin, "Fault").id;
    processor.push_event(
        0,
        PluginEvent::Param {
            id: fault,
            value: 1.0,
        },
    );
    wait_status(&processor, Status::Crashed);
    pump_until(&processor, |out| all(out, 0.5));
}

#[test]
fn a_hang_saving_state_is_killed() {
    let bundle = Bundle::new("hang");
    let mut config = Config::realtime(RATE, BLOCK);
    config.request_timeout = Duration::from_millis(300);
    let plugin = bundle.load(LV2_GAIN, &config);
    set(&plugin, "Fault", 3.0);
    assert!(plugin.save_state().is_err());
    assert_eq!(plugin.status(), Status::Hung);
}

#[test]
fn ports_and_worker_state_round_trip() {
    let bundle = Bundle::new("state");
    let config = Config::offline(RATE, BLOCK);
    let first = bundle.load(LV2_WORKER, &config);
    assert!(first.info().has_state);
    set(&first, "Load", 3.0);
    let processor = first.processor();
    // Offline, the worker's answer is in before the next block.
    block(&processor, 0.5);
    assert!(all(&block(&processor, 0.5), 3.0));
    let saved = first.save_state().unwrap();
    drop(first);

    let second = bundle.load(LV2_WORKER, &config);
    assert!(second.load_state(b"xx").is_err());
    second.load_state(&saved).unwrap();
    assert_eq!(param(&second, "Load").value, 3.0);
    let processor = second.processor();
    block(&processor, 0.5);
    assert!(all(&block(&processor, 0.5), 3.0));
    assert_eq!(second.status(), Status::Running);
}

/// Run an impulse through an offline plugin and say how late it comes out.
fn measured_delay(processor: &PluginProcessor) -> usize {
    let flush = vec![0.0; 8192];
    let mut input = flush.clone();
    let (mut l, mut r) = (flush.clone(), flush.clone());
    processor.process(&flush, &flush, &mut l, &mut r);
    input[0] = 1.0;
    processor.process(&input, &input, &mut l, &mut r);
    l.iter().position(|&s| s == 1.0).expect("the impulse")
}

#[test]
fn latency_is_known_after_loading_and_follows_changes() {
    let bundle = Bundle::new("latency");
    let plugin = bundle.load(LV2_DELAY, &Config::offline(RATE, BLOCK));
    assert_eq!(plugin.info().latency, 64);
    assert_eq!(measured_delay(&plugin.processor()), 64);

    let second = bundle.load(LV2_DELAY, &Config::offline(RATE, BLOCK));
    set(&second, "Delay", 300.0);
    second.settle().unwrap();
    assert_eq!(second.latency(), 300);
    assert_eq!(measured_delay(&second.processor()), 300);

    let live = bundle.load(LV2_DELAY, &Config::realtime(RATE, BLOCK));
    let processor = live.processor();
    block(&processor, 0.5);
    set(&live, "Delay", 1000.0);
    pump_until(&processor, |_| processor.latency() == BLOCK + 1000);
}

#[test]
fn an_instrument_plays_notes() {
    let bundle = Bundle::new("sine");
    let plugin = bundle.load(LV2_SINE, &Config::offline(48_000.0, BLOCK));
    let info = plugin.info();
    assert!(info.note_input);
    assert_eq!((info.audio_inputs, info.audio_outputs), (0, 1));
    let processor = plugin.processor();
    let note = |on: bool| {
        let (channel, key, velocity) = (0, 69, 100);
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
    };
    let peak = |out: &[f32]| out.iter().fold(0.0f32, |p, s| p.max(s.abs()));
    processor.push_event(100, note(true));
    let out = block(&processor, 0.0);
    assert!(all(&out[..100], 0.0));
    assert!((peak(&out) - 0.25).abs() < 0.001);
    processor.push_event(0, PluginEvent::AllNotesOff);
    assert!(all(&block(&processor, 0.0), 0.0));
}

#[test]
fn a_sidechain_reaches_its_ports() {
    let bundle = Bundle::new("sidechain");
    let plugin = bundle.load(LV2_SIDECHAIN, &Config::offline(RATE, BLOCK));
    assert_eq!(plugin.info().sidechain_inputs, 2);
    assert_eq!(plugin.info().audio_inputs, 2);
    let processor = plugin.processor();
    let input = vec![0.25; 1000];
    let key = vec![0.5; 1000];
    let (mut l, mut r) = (vec![0.0; 1000], vec![0.0; 1000]);
    processor.process_keyed(&input, &input, &key, &key, &mut l, &mut r);
    assert!(all(&l, 0.75) && all(&r, 0.75));
    assert!(all(&block(&processor, 0.5), 0.5));
}

#[test]
fn the_transport_reaches_the_plugin() {
    let bundle = Bundle::new("clock");
    let plugin = bundle.load(LV2_CLOCK, &Config::offline(RATE, BLOCK));
    let processor = plugin.processor();
    let silence = vec![0.0; 1000];
    let run = || {
        let (mut l, mut r) = (vec![0.0; 1000], vec![0.0; 1000]);
        processor.process(&silence, &silence, &mut l, &mut r);
        (l, r)
    };
    let near = |got: f32, want: f64| {
        assert!(
            (f64::from(got) * 1000.0 - want).abs() < 1e-3,
            "{got} {want}"
        )
    };
    let quarters = |frames: usize, tempo: f64| frames as f64 / RATE * tempo / 60.0;
    near(run().0[0], 0.0);
    let at = |tempo, beats| Transport {
        playing: true,
        tempo,
        beats,
        seconds: 1.0,
        numerator: 3,
        denominator: 4,
        bar: None,
    };
    processor.push_transport(0, &at(120.0, 8.0));
    processor.push_transport(600, &at(90.0, 20.0));
    let (l, r) = run();
    near(l[0], 120.0);
    near(r[599], 8.0 + quarters(599, 120.0));
    near(r[600], 20.0);
    let (l, r) = run();
    near(l[0], 90.0);
    near(r[0], 20.0 + quarters(400, 90.0));
    assert_eq!(processor.dropped_events(), 0);
}

#[test]
fn a_plugin_with_nothing_to_save_still_restores_its_ports() {
    let bundle = Bundle::new("no-state");
    let config = Config::offline(RATE, BLOCK);
    let first = bundle.load(LV2_GAIN, &config);
    set(&first, "Gain", 0.25);
    let saved = first.save_state().unwrap();
    let second = bundle.load(LV2_GAIN, &config);
    second.load_state(&saved).unwrap();
    assert_eq!(param(&second, "Gain").value, 0.25);
    assert!(all(&block(&second.processor(), 1.0), 0.25));
}

/// The window here is the test plugin's pretence of one: nothing is shown, and
/// the parent is only a number.
#[test]
fn a_window_is_embedded_resized_heard_and_closed() {
    let bundle = Bundle::new("gui");
    let plugin = bundle.load(LV2_GAIN, &Config::offline(RATE, BLOCK));
    assert!(plugin.info().gui);
    assert!(plugin.resize_gui(10, 10).is_err(), "not open yet");
    let processor = plugin.processor();

    let size = plugin.open_gui(4242).unwrap();
    assert_eq!((size.width, size.height), GUI_SIZE);
    assert!(size.resizable);
    // Told the gain, the window turns it down and asks for a width that
    // depends on its parent.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let poll = |done: &mut dyn FnMut(mm_plugin::GuiState) -> bool| {
        while !done(plugin.poll_gui().unwrap()) {
            assert!(std::time::Instant::now() < deadline, "timed out");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };
    let mut asked = 0;
    poll(&mut |state| {
        asked = state.resize.map_or(0, |size| size.width);
        asked != 0
    });
    assert_eq!(asked, GUI_WIDTH + 42);
    assert!(block(&processor, 1.0).iter().all(|&s| s == GUI_GAIN as f32));
    assert_eq!(param(&plugin, "Gain").value, GUI_GAIN);

    let size = plugin.resize_gui(457, 300).unwrap();
    assert_eq!((size.width, size.height), (450, 300));
    plugin.close_gui().unwrap();
    assert!(!plugin.poll_gui().unwrap().open);
    assert!(plugin.open_gui(GUI_REFUSED_PARENT).is_err());
    plugin.open_gui(GUI_CLOSING_PARENT).unwrap();
    poll(&mut |state| state.closed);
    plugin.open_gui(7).unwrap();

    let none = bundle.load(LV2_SINE, &Config::offline(RATE, BLOCK));
    assert!(!none.info().gui);
    assert!(none.open_gui(1).is_err());
}
