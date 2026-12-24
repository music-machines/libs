//! Loading and running the test plugin in a real host process. No audio device
//! or window is involved.

mod common;

use std::time::Duration;

use common::*;
use mm_plugin::{
    find_plugin_files, scan_files, Config, GuiState, Plugin, PluginEffect, PluginEvent,
    PluginInstrument, Status, Transport,
};
use mm_plugin_test::{
    CLOCK_ID, DELAY_FRAMES, DELAY_ID, GAIN_ID, GUI_CLOSING_PARENT, GUI_GAIN, GUI_REFUSED_PARENT,
    GUI_SIZE, GUI_WIDTH, LATE_ID, MULTI_ID, PARAM_DELAY, PARAM_FAULT, PARAM_GAIN, PORTS_ID,
    SIDECHAIN_ID, SINE_ID, TRANSPOSE_ID,
};

#[test]
fn scanning_survives_bad_files() {
    let fixture = Fixture::new("scan");
    mm_plugin_test::clap_file(&fixture.dir, "crash-on-scan.clap").unwrap();
    mm_plugin_test::clap_file(&fixture.dir, "hang-on-scan.clap").unwrap();
    std::fs::write(fixture.dir.join("junk.clap"), b"not a library").unwrap();
    std::fs::write(fixture.dir.join("ignored.txt"), b"").unwrap();

    let files = find_plugin_files(&[fixture.dir.to_path_buf()]);
    assert_eq!(files.len(), 4);
    let report = scan_files(&host(), &files, Duration::from_secs(2));

    let ids: Vec<_> = report
        .plugins
        .iter()
        .map(|p| p.descriptor.id.as_str())
        .collect();
    assert_eq!(
        ids,
        [
            GAIN_ID,
            SINE_ID,
            DELAY_ID,
            LATE_ID,
            PORTS_ID,
            CLOCK_ID,
            SIDECHAIN_ID,
            MULTI_ID,
            TRANSPOSE_ID
        ]
    );
    assert!(report.plugins[1].descriptor.is_instrument());
    assert!(!report.plugins[0].descriptor.is_instrument());
    assert_eq!(report.failures.len(), 3, "{:?}", report.failures);
}

#[test]
fn loading_errors_are_reported() {
    let fixture = Fixture::new("errors");
    let config = Config::realtime(RATE, BLOCK);
    let missing = Plugin::load(&host(), &fixture.clap, "no.such.plugin", &config);
    assert!(missing.err().unwrap().to_string().contains("no plugin"));
    let junk = fixture.dir.join("junk.clap");
    std::fs::write(&junk, b"not a library").unwrap();
    assert!(Plugin::load(&host(), &junk, GAIN_ID, &config).is_err());
    let crash = mm_plugin_test::clap_file(&fixture.dir, "crash-on-scan.clap").unwrap();
    assert!(Plugin::load(&host(), &crash, GAIN_ID, &config).is_err());
}

#[test]
fn offline_processing_has_no_added_latency() {
    let fixture = Fixture::new("offline");
    let plugin = fixture.load(GAIN_ID, &Config::offline(RATE, BLOCK));
    let processor = plugin.processor();
    assert_eq!(processor.latency(), 0);
    plugin.set_param(PARAM_GAIN, 0.5).unwrap();

    let input: Vec<f32> = (0..1000).map(|i| (i as f32 * 0.01).sin()).collect();
    let (mut l, mut r) = (vec![0.0; 1000], vec![0.0; 1000]);
    // Longer than the host's block, so it goes across in pieces.
    processor.process(&input, &input, &mut l, &mut r);
    for i in 0..1000 {
        assert_eq!(l[i], input[i] * 0.5, "frame {i}");
        assert_eq!(r[i], input[i] * 0.5);
    }
    assert_eq!(processor.late_blocks(), 0);
}

#[test]
fn realtime_processing_is_one_block_late() {
    let fixture = Fixture::new("realtime");
    let plugin = fixture.load(GAIN_ID, &Config::realtime(RATE, BLOCK));
    plugin.set_param(PARAM_GAIN, 0.5).unwrap();
    let processor = plugin.processor();
    assert_eq!(processor.latency(), BLOCK);

    assert!(all(&block(&processor, 0.5), 0.0), "pipeline fill is silent");
    pump_until(&processor, |out| all(out, 0.25));
}

#[test]
fn extra_outputs_and_the_notes_a_plugin_sends() {
    let fixture = Fixture::new("multi");
    let config = Config::offline(RATE, BLOCK);
    let multi = fixture.load(MULTI_ID, &config);
    let names: Vec<_> = multi.info().aux_outputs.iter().map(|p| &p.name).collect();
    assert_eq!(names, ["Out 2", "Out 3", "Out 4"]);
    outputs_are_separate(&multi, 3);
    notes_come_out(&fixture.load(TRANSPOSE_ID, &config));
}

#[test]
fn extra_outputs_stay_aligned_in_real_time_and_stop_when_bypassed() {
    let fixture = Fixture::new("multi-live");
    let multi = fixture.load(MULTI_ID, &Config::realtime(RATE, BLOCK));
    let processor = multi.processor();
    processor.push_event(
        0,
        PluginEvent::NoteOn {
            channel: 0,
            key: 61,
            velocity: 127,
        },
    );
    let (mut l, mut r) = (vec![0.0; BLOCK], vec![0.0; BLOCK]);
    pump_until(&processor, |_| {
        processor.read_output(0, &mut l, &mut r);
        all(&l, 1.0)
    });
    processor.set_bypass(true);
    block_of(&processor, BLOCK);
    processor.read_output(0, &mut l, &mut r);
    assert!(all(&l, 0.0));
}

#[test]
fn a_sidechain_reaches_the_plugins_second_input() {
    let fixture = Fixture::new("sidechain");
    let plugin = fixture.load(SIDECHAIN_ID, &Config::offline(RATE, BLOCK));
    assert_eq!(plugin.info().sidechain_inputs, 2);
    let processor = plugin.processor();

    let input: Vec<f32> = (0..1000).map(|i| (i as f32 * 0.01).sin()).collect();
    let key: Vec<f32> = (0..1000).map(|i| (i as f32 * 0.03).cos()).collect();
    let (mut l, mut r) = (vec![0.0; 1000], vec![0.0; 1000]);
    processor.process_keyed(&input, &input, &key, &key, &mut l, &mut r);
    for i in 0..1000 {
        assert_eq!(l[i], input[i] + key[i], "frame {i}");
        assert_eq!(r[i], input[i] + key[i]);
    }
    // Without a key the sidechain is silent, not left over.
    assert!(all(&block(&processor, 0.5), 0.5));

    let gain = fixture.load(GAIN_ID, &Config::offline(RATE, BLOCK));
    assert_eq!(gain.info().sidechain_inputs, 0);
}

#[test]
fn events_land_on_their_frame() {
    let fixture = Fixture::new("events");
    let plugin = fixture.load(GAIN_ID, &Config::offline(RATE, BLOCK));
    let processor = plugin.processor();
    block(&processor, 1.0);
    processor.push_event(
        100,
        PluginEvent::Param {
            id: PARAM_GAIN,
            value: 0.0,
        },
    );
    let out = block(&processor, 1.0);
    assert!(all(&out[..100], 1.0));
    assert!(all(&out[100..], 0.0));
}

#[test]
fn parameters_and_state_round_trip() {
    let fixture = Fixture::new("state");
    let config = Config::realtime(RATE, BLOCK);
    let plugin = fixture.load(GAIN_ID, &config);
    assert!(plugin.info().has_state);
    assert!(!plugin.info().note_input);

    let params = plugin.params().unwrap();
    assert_eq!(params[0].name, "Gain");
    assert_eq!((params[0].value, params[0].max), (1.0, 2.0));
    assert!(params[0].automatable && !params[0].stepped);
    assert!(params[1].stepped);

    // No audio is running, so these have to be flushed to the plugin.
    plugin.set_param(PARAM_GAIN, 0.25).unwrap();
    assert_eq!(plugin.params().unwrap()[0].value, 0.25);
    let saved = plugin.save_state().unwrap();
    drop(plugin);

    let again = fixture.load(GAIN_ID, &config);
    again.load_state(&saved).unwrap();
    assert_eq!(again.params().unwrap()[0].value, 0.25);
    assert!(again.load_state(b"xx").is_err());
    assert_eq!(again.status(), Status::Running);
}

#[test]
fn plugin_latency_is_reported_and_real() {
    let fixture = Fixture::new("latency");
    let plugin = fixture.load(DELAY_ID, &Config::offline(RATE, BLOCK));
    assert_eq!(plugin.info().latency as usize, DELAY_FRAMES);
    assert_eq!(plugin.latency(), DELAY_FRAMES);
    let out = block(&plugin.processor(), 1.0);
    assert!(all(&out[..DELAY_FRAMES], 0.0));
    assert!(all(&out[DELAY_FRAMES..], 1.0));

    let live = fixture.load(DELAY_ID, &Config::realtime(RATE, BLOCK));
    assert_eq!(live.latency(), BLOCK + DELAY_FRAMES);
}

#[test]
fn an_instrument_plays_notes() {
    use mm_midi::{offline, MidiClip, MidiNode, TempoMap};

    let fixture = Fixture::new("sine");
    let plugin = fixture.load(SINE_ID, &Config::offline(48_000.0, BLOCK));
    assert!(plugin.info().note_input);
    assert_eq!(plugin.info().audio_inputs, 0);

    let mut clip = MidiClip::new(480);
    clip.note(480, 480, 0, 69, 127);
    let events = clip.schedule(&TempoMap::constant(480, 120.0), 48_000, 0);
    let mut graph = mm_graph::GraphBuilder::new();
    let node = graph.add(MidiNode::new(
        PluginInstrument::new(plugin.processor(), BLOCK),
        events,
    ));
    let mut graph = graph.compile(node, BLOCK).unwrap();
    let audio = offline::render(&mut graph, 48_000, 0, 72_000, BLOCK).unwrap();

    // Half a second of silence, half a second of tone, then silence.
    assert!(all(&audio.l[..24_000], 0.0));
    let peak = audio.l[24_000..48_000]
        .iter()
        .fold(0.0f32, |p, &s| p.max(s.abs()));
    assert!((peak - 0.25).abs() < 0.001, "{peak}");
    assert!(all(&audio.l[48_000..], 0.0));
}

#[test]
fn an_effect_node_runs_in_a_graph_and_survives_a_rebuild() {
    let fixture = Fixture::new("node");
    let plugin = fixture.load(GAIN_ID, &Config::offline(RATE, BLOCK));
    plugin.set_param(PARAM_GAIN, 0.5).unwrap();
    let build = || {
        let mut graph = mm_graph::GraphBuilder::new();
        let source = graph.add(mm_graph::SineSource::new(440.0, 48_000.0, 0.8));
        let effect = graph.add(PluginEffect(plugin.processor()));
        graph.connect(source, effect);
        graph.compile(effect, BLOCK).unwrap()
    };
    let mut first = build();
    let mut second = build();
    for graph in [&mut first, &mut second] {
        let out = graph.process(BLOCK).unwrap();
        let peak = out.l.iter().fold(0.0f32, |p, &s| p.max(s.abs()));
        assert!((0.39..=0.4).contains(&peak), "{peak}");
    }
}

#[test]
fn bypass_passes_the_dry_signal() {
    let fixture = Fixture::new("bypass");
    let plugin = fixture.load(GAIN_ID, &Config::offline(RATE, BLOCK));
    plugin.set_param(PARAM_GAIN, 0.0).unwrap();
    let processor = plugin.processor();
    assert!(all(&block(&processor, 0.5), 0.0));
    processor.set_bypass(true);
    assert!(all(&block(&processor, 0.5), 0.5));
    processor.set_bypass(false);
    assert!(all(&block(&processor, 0.5), 0.0));
}

#[test]
fn killing_the_host_process_bypasses_the_plugin() {
    let fixture = Fixture::new("kill");
    let plugin = fixture.load(GAIN_ID, &Config::realtime(RATE, BLOCK));
    plugin.set_param(PARAM_GAIN, 0.5).unwrap();
    let processor = plugin.processor();
    pump_until(&processor, |out| all(out, 0.25));

    let killed = std::process::Command::new("kill")
        .args(["-9", &plugin.pid().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    wait_status(&processor, Status::Crashed);
    pump_until(&processor, |out| all(out, 0.5));
    assert!(plugin.params().is_err());
}

#[test]
fn a_crash_in_processing_bypasses_the_plugin() {
    let fixture = Fixture::new("crash");
    let plugin = fixture.load(GAIN_ID, &Config::realtime(RATE, BLOCK));
    let processor = plugin.processor();
    pump_until(&processor, |out| all(out, 0.5));
    processor.push_event(
        0,
        PluginEvent::Param {
            id: PARAM_FAULT,
            value: 1.0,
        },
    );
    wait_status(&processor, Status::Crashed);
    pump_until(&processor, |out| all(out, 0.5));
}

#[test]
fn a_hang_in_processing_is_killed() {
    let fixture = Fixture::new("hang");
    let mut config = Config::realtime(RATE, BLOCK);
    config.hang_timeout = Duration::from_millis(200);
    let plugin = fixture.load(GAIN_ID, &config);
    let processor = plugin.processor();
    processor.push_event(
        0,
        PluginEvent::Param {
            id: PARAM_FAULT,
            value: 2.0,
        },
    );
    let started = std::time::Instant::now();
    wait_status(&processor, Status::Hung);
    assert!(started.elapsed() < Duration::from_secs(3));
    pump_until(&processor, |out| all(out, 0.5));
}

#[test]
fn a_hang_during_an_offline_render_ends_it() {
    let fixture = Fixture::new("hang-offline");
    let mut config = Config::offline(RATE, BLOCK);
    config.hang_timeout = Duration::from_millis(200);
    let plugin = fixture.load(GAIN_ID, &config);
    let processor = plugin.processor();
    processor.push_event(
        0,
        PluginEvent::Param {
            id: PARAM_FAULT,
            value: 2.0,
        },
    );
    assert!(all(&block(&processor, 0.5), 0.5));
    assert_eq!(processor.status(), Status::Hung);
}

#[test]
fn a_hang_saving_state_is_killed() {
    let fixture = Fixture::new("hang-save");
    let mut config = Config::realtime(RATE, BLOCK);
    config.request_timeout = Duration::from_millis(300);
    let plugin = fixture.load(GAIN_ID, &config);
    plugin.set_param(PARAM_FAULT, 3.0).unwrap();
    assert!(plugin.save_state().is_err());
    assert_eq!(plugin.status(), Status::Hung);
}

#[test]
fn dropping_the_plugin_stops_it() {
    let fixture = Fixture::new("drop");
    let plugin = fixture.load(GAIN_ID, &Config::realtime(RATE, BLOCK));
    let processor = plugin.processor();
    let pid = plugin.pid();
    drop(plugin);
    assert_eq!(processor.status(), Status::Stopped);
    assert!(
        !std::path::Path::new(&format!("/proc/{pid}")).exists() || cfg!(not(target_os = "linux"))
    );
    pump_until(&processor, |out| all(out, 0.5));
}

/// Run an impulse through an offline plugin and say how late it comes out.
fn measured_delay(processor: &mm_plugin::PluginProcessor) -> usize {
    let flush = vec![0.0; 8192];
    let mut input = flush.clone();
    let (mut l, mut r) = (flush.clone(), flush.clone());
    processor.process(&flush, &flush, &mut l, &mut r);
    input[0] = 1.0;
    processor.process(&input, &input, &mut l, &mut r);
    l.iter().position(|&s| s == 1.0).expect("the impulse")
}

#[test]
fn a_latency_found_while_processing_is_known_after_loading() {
    let fixture = Fixture::new("late-load");
    let plugin = fixture.load(LATE_ID, &Config::offline(RATE, BLOCK));
    assert_eq!(plugin.info().latency as usize, DELAY_FRAMES);
    assert_eq!(plugin.info().tail as usize, DELAY_FRAMES);
    assert_eq!(plugin.latency(), DELAY_FRAMES);
    assert_eq!(measured_delay(&plugin.processor()), DELAY_FRAMES);
}

#[test]
fn restoring_state_before_processing_updates_the_latency() {
    let fixture = Fixture::new("late-state");
    let config = Config::offline(RATE, BLOCK);
    let first = fixture.load(LATE_ID, &config);
    first.set_param(PARAM_DELAY, 300.0).unwrap();
    first.settle().unwrap();
    assert_eq!(first.latency(), 300);
    let second = fixture.load(LATE_ID, &config);
    second.load_state(&first.save_state().unwrap()).unwrap();
    second.settle().unwrap();
    assert_eq!(second.latency(), 300);
    assert_eq!(measured_delay(&second.processor()), 300);
}

#[test]
fn a_latency_change_while_running_restarts_the_plugin() {
    let fixture = Fixture::new("late-running");
    let plugin = fixture.load(LATE_ID, &Config::realtime(RATE, BLOCK));
    let processor = plugin.processor();
    assert_eq!(processor.latency(), BLOCK + DELAY_FRAMES);
    block(&processor, 0.5);
    plugin.set_param(PARAM_DELAY, 1000.0).unwrap();
    pump_until(&processor, |_| processor.latency() == BLOCK + 1000);
    assert_eq!(processor.tail(), 1000);
    // It is processing again, not just passing the dry signal.
    pump_until(&processor, |out| all(out, 0.5));
    assert_eq!(processor.status(), Status::Running);
}

#[test]
fn a_plugin_with_many_output_ports_plays_its_main_one() {
    let fixture = Fixture::new("ports");
    let plugin = fixture.load(PORTS_ID, &Config::offline(RATE, BLOCK));
    assert!(all(&block(&plugin.processor(), 0.25), 0.25));
}

#[test]
fn a_plugin_path_stays_aligned_with_a_dry_one() {
    use mm_graph::{Buf, Bus, GraphBuilder, Node};
    struct Impulse;
    impl Node for Impulse {
        fn process(&mut self, _: &Buf, _: &mut Buf, _: usize) {}
        fn process_at(&mut self, position: u64, _: &Buf, out: &mut Buf, frames: usize) {
            for i in 0..frames {
                let s = f32::from(u8::from(position + i as u64 == 100));
                (out.l[i], out.r[i]) = (s, s);
            }
        }
    }
    let fixture = Fixture::new("aligned");
    let plugin = fixture.load(LATE_ID, &Config::offline(RATE, BLOCK));
    let mut g = GraphBuilder::new();
    let source = g.add(Impulse);
    let insert = g.add(PluginEffect(plugin.processor()));
    let master = g.add(Bus);
    g.connect(source, insert);
    g.connect(insert, master);
    g.connect(source, master);
    let mut graph = g.compile(master, BLOCK).unwrap();
    assert_eq!(graph.latency(), DELAY_FRAMES);
    let mut out = Vec::new();
    for block in 0..4 {
        let buf = graph.process_at((block * BLOCK) as u64, BLOCK).unwrap();
        out.extend_from_slice(&buf.l[..BLOCK]);
    }
    assert_eq!(out.iter().position(|&s| s != 0.0), Some(100 + DELAY_FRAMES));
    assert_eq!(out[100 + DELAY_FRAMES], 2.0);
}

#[test]
fn the_transport_reaches_the_plugin_and_runs_on_between_calls() {
    let fixture = Fixture::new("clock");
    let plugin = fixture.load(CLOCK_ID, &Config::offline(RATE, BLOCK));
    let processor = plugin.processor();
    let silence = vec![0.0; 1000];
    let run = || {
        let (mut l, mut r) = (vec![0.0; 1000], vec![0.0; 1000]);
        processor.process(&silence, &silence, &mut l, &mut r);
        (l, r)
    };
    // The plugin's numbers are thousandths.
    let near = |got: f32, want: f64| {
        assert!(
            (f64::from(got) * 1000.0 - want).abs() < 1e-3,
            "{got} {want}"
        )
    };
    // Quarter notes in `frames` at `tempo`.
    let quarters = |frames: usize, tempo: f64| frames as f64 / RATE * tempo / 60.0;

    near(run().0[0], 0.0); // nothing said yet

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
    near(l[600], 90.0);
    near(r[600], 20.0);
    near(r[999], 20.0 + quarters(399, 90.0));
    // Not said again: it carries on.
    let (l, r) = run();
    near(l[0], 90.0);
    near(r[0], 20.0 + quarters(400, 90.0));

    // Stopped, it stays where it is.
    processor.push_transport(
        0,
        &Transport {
            playing: false,
            ..at(90.0, 2.0)
        },
    );
    let (l, r) = run();
    near(l[999], -90.0);
    near(r[999], 2.0);
    near(run().1[0], 2.0);
    assert_eq!(processor.dropped_events(), 0);
}

/// Poll the window until `done`, or a few seconds pass.
fn gui_until(plugin: &Plugin, mut done: impl FnMut(GuiState) -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !done(plugin.poll_gui().unwrap()) {
        assert!(std::time::Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The window here is the test plugin's pretence of one: nothing is shown, and
/// the parent is only a number.
#[test]
fn a_window_is_embedded_resized_heard_and_closed() {
    let fixture = Fixture::new("gui");
    let plugin = fixture.load(GAIN_ID, &Config::offline(RATE, BLOCK));
    assert!(plugin.info().gui);
    assert!(plugin.resize_gui(10, 10).is_err(), "not open yet");
    let processor = plugin.processor();

    let size = plugin.open_gui(4242).unwrap();
    assert_eq!((size.width, size.height), GUI_SIZE);
    assert!(size.resizable);
    assert!(plugin.open_gui(4242).is_err(), "already open");
    // The parent got there, and the timer and descriptor ran: the window asks
    // for a width that depends on it, and has moved the gain.
    let mut asked = None;
    gui_until(&plugin, |state| {
        asked = state.resize;
        asked.is_some()
    });
    assert_eq!(asked.unwrap().width, GUI_WIDTH + 42);
    assert!(all(&block(&processor, 1.0), GUI_GAIN as f32));
    let gain = plugin.params().unwrap();
    let gain = gain.iter().find(|p| p.id == PARAM_GAIN).unwrap();
    assert_eq!(gain.value, GUI_GAIN);
    assert!(plugin.poll_gui().unwrap().resize.is_none(), "told once");

    let size = plugin.resize_gui(457, 300).unwrap();
    assert_eq!((size.width, size.height), (450, 300));
    plugin.close_gui().unwrap();
    assert!(!plugin.poll_gui().unwrap().open);
    plugin.close_gui().unwrap();

    assert!(plugin.open_gui(GUI_REFUSED_PARENT).is_err());
    plugin.open_gui(GUI_CLOSING_PARENT).unwrap();
    gui_until(&plugin, |state| {
        assert!(state.open || state.closed);
        state.closed
    });
    assert!(!plugin.poll_gui().unwrap().open);
    plugin.open_gui(7).unwrap();

    let none = fixture.load(SINE_ID, &Config::offline(RATE, BLOCK));
    assert!(!none.info().gui);
    assert!(none.open_gui(1).is_err());
}
