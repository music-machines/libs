//! Renders the committed demo file and checks the pitches and timing of what
//! comes out.

mod common;
use common::*;
use mm_midi::Smf;
use mm_synth::{Synth, SynthParams};

#[test]
fn demo_file_renders_the_scale_and_chord_on_time() {
    let smf = Smf::parse(include_bytes!("../examples/demo.mid")).unwrap();
    assert_eq!(smf.tempo.bpm_at(0), 120.0);
    let events = smf.clip.schedule(&smf.tempo, SR, 0);
    assert_eq!(events.len(), 24); // 12 notes, on and off
    let out = render(
        Synth::new(SynthParams::default(), SR),
        events,
        6 * SR as usize,
        512,
    );

    // The scale: one eighth note (12 000 frames) each.
    let scale = [60u8, 62, 64, 65, 67, 69, 71, 72];
    for (i, &key) in scale.iter().enumerate() {
        let start = i * 12_000;
        let at = |k: u8| tone(&out.l, start + 1_000, start + 9_000, hz(k));
        let here = at(key);
        assert!(here > 0.03, "note {i} (key {key}) is missing: {here}");
        // Louder than the semitones either side.
        assert!(
            here > 2.0 * at(key - 1) && here > 2.0 * at(key + 1),
            "note {i} pitch"
        );
    }

    // The chord starts at tick 1920 = 2 s and holds for 1.5 s.
    let (from, to) = (2 * SR as usize + 4_000, 2 * SR as usize + 60_000);
    for key in [48u8, 60, 64, 67] {
        assert!(tone(&out.l, from, to, hz(key)) > 0.02, "chord note {key}");
    }
    // Everything has died away two seconds after the last note ends.
    assert!(rms(&out.l[out.l.len() - 4_800..]) < 1e-3);
    assert!(out.l.iter().all(|s| s.abs() < 1.0), "no clipping");
}
