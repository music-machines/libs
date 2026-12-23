#![allow(dead_code)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use mm_plugin::{Config, HostCommand, Plugin, PluginEvent, PluginProcessor, Status};
use mm_testdir::TestDir;

pub const RATE: f64 = 48_000.0;
pub const BLOCK: usize = 256;

pub fn host() -> HostCommand {
    HostCommand::new(env!("CARGO_BIN_EXE_mm-plugin-host"))
}

/// A folder of our own holding a copy of the test plugin.
pub struct Fixture {
    pub dir: TestDir,
    pub clap: PathBuf,
}

impl Fixture {
    pub fn new(test: &str) -> Self {
        let dir = TestDir::new(&format!("mm-plugin-{test}"));
        let clap = mm_plugin_test::clap_file(&dir, "test.clap").unwrap();
        Self { dir, clap }
    }

    pub fn load(&self, id: &str, config: &Config) -> Plugin {
        Plugin::load(&host(), &self.clap, id, config).unwrap()
    }
}

/// Run one block of a constant signal, returning the left output.
pub fn block(processor: &PluginProcessor, level: f32) -> Vec<f32> {
    let input = vec![level; BLOCK];
    let (mut l, mut r) = (vec![0.0; BLOCK], vec![0.0; BLOCK]);
    processor.process(&input, &input, &mut l, &mut r);
    l
}

/// Keep processing, at about the speed of a device, until `done` or a few
/// seconds pass.
pub fn pump_until(processor: &PluginProcessor, mut done: impl FnMut(&[f32]) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let out = block(processor, 0.5);
        if done(&out) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out: {:?}",
            processor.status()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub fn wait_status(processor: &PluginProcessor, status: Status) {
    pump_until(processor, |_| processor.status() == status);
}

pub fn all(out: &[f32], value: f32) -> bool {
    out.iter().all(|&s| (s - value).abs() < 1e-6)
}

fn held(key: u8) -> PluginEvent {
    PluginEvent::NoteOn {
        channel: 0,
        key,
        velocity: 127,
    }
}

fn main_and_aux(processor: &PluginProcessor, frames: usize) -> [Vec<f32>; 3] {
    let silence = vec![0.0; frames];
    let [mut main, mut r, mut aux, mut aux_r] = std::array::from_fn(|_| vec![0.0; frames]);
    processor.process(&silence, &silence, &mut main, &mut r);
    processor.read_output(0, &mut aux, &mut aux_r);
    assert_eq!(aux, aux_r);
    let [mut none, mut none_r] = std::array::from_fn(|_| vec![1.0; frames]);
    processor.read_output(30, &mut none, &mut none_r);
    assert!(all(&none, 0.0), "no such port");
    [main, r, aux]
}

/// The multi-output instrument: key 64 sounds on the main output and key 61 on
/// the first of the `aux` others, each from the frame it was played.
pub fn outputs_are_separate(multi: &Plugin, aux: usize) {
    let ports = &multi.info().aux_outputs;
    assert_eq!(ports.len(), aux, "{ports:?}");
    assert!(ports.iter().all(|p| p.channels == 2), "{ports:?}");
    let processor = multi.processor();
    processor.push_event(100, held(64));
    processor.push_event(600, held(61));
    // Longer than the host's block, so it goes across in pieces.
    let [main, _, other] = main_and_aux(&processor, 1000);
    assert!(all(&main[..100], 0.0) && all(&main[100..], 1.0));
    assert!(all(&other[..600], 0.0) && all(&other[600..], 1.0));
    assert_eq!(processor.late_blocks(), 0);
}

/// The note effect: what goes in comes out an octave up, on its frame.
pub fn notes_come_out(transpose: &Plugin) {
    let info = transpose.info();
    assert!(info.note_input && info.note_output, "{info:?}");
    assert_eq!(info.audio_outputs, 0);
    let processor = transpose.processor();
    processor.push_event(100, held(60));
    processor.push_event(
        700,
        PluginEvent::NoteOff {
            channel: 0,
            key: 60,
            velocity: 0,
        },
    );
    block_of(&processor, 1000);
    let mut said = Vec::new();
    processor.take_midi(|at, m| said.push((at, m[0] & 0xf0, m[1])));
    assert_eq!(said, [(100, 0x90, 72), (700, 0x80, 72)]);
    assert!(processor.heard());
    said.clear();
    processor.take_midi(|at, m| said.push((at, m[0], m[1])));
    assert!(said.is_empty(), "taken once");
}

/// One block of silence of any length.
pub fn block_of(processor: &PluginProcessor, frames: usize) {
    let silence = vec![0.0; frames];
    let (mut l, mut r) = (silence.clone(), silence.clone());
    processor.process(&silence, &silence, &mut l, &mut r);
}
