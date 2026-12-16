//! SoundFont playback, with a tiny generated font.

use mm_midi::{Instrument, MidiMessage};
use mm_synth::{SoundFont, SoundFontParams, SoundFontSynth, DRUM_BANK};

const RATE: u32 = 44_100;

fn font() -> SoundFont {
    SoundFont::read(&mut mm_testing::sf2::tiny().as_slice()).unwrap()
}

/// Dry, so what is measured is the sample.
fn params() -> SoundFontParams {
    SoundFontParams {
        effects: false,
        ..SoundFontParams::default()
    }
}

fn gm() -> SoundFontSynth {
    SoundFontSynth::new(&font(), RATE, &params()).unwrap()
}

fn on(channel: u8, key: u8) -> MidiMessage {
    MidiMessage::NoteOn {
        channel,
        key,
        velocity: 127,
    }
}

fn program(channel: u8, program: u8) -> MidiMessage {
    MidiMessage::ProgramChange { channel, program }
}

fn render(synth: &mut SoundFontSynth, frames: usize, block: usize) -> Vec<f32> {
    let (mut l, mut r) = (vec![0.0; frames], vec![0.0; frames]);
    for (l, r) in l.chunks_mut(block).zip(r.chunks_mut(block)) {
        synth.render(l, r);
    }
    l
}

fn played(mut synth: SoundFontSynth, events: &[MidiMessage]) -> Vec<f32> {
    for &e in events {
        synth.event(e);
    }
    render(&mut synth, 4_410, 512)
}

fn rms(x: &[f32]) -> f32 {
    (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
}

/// Peak over RMS: about 1.41 for a sine, about 1 for a square.
fn crest(x: &[f32]) -> f32 {
    x.iter().fold(0.0f32, |m, v| m.max(v.abs())) / rms(x)
}

#[test]
fn presets_are_listed_by_bank_and_program() {
    let got: Vec<_> = font()
        .presets()
        .into_iter()
        .map(|p| (p.bank, p.program, p.name))
        .collect();
    assert_eq!(
        got,
        [
            (0, 0, "Sine".to_string()),
            (0, 1, "Square".to_string()),
            (DRUM_BANK, 0, "Noise Kit".to_string()),
        ]
    );
    assert!(font().sample_bytes() > 0);
}

#[test]
fn a_bad_file_is_an_error() {
    assert!(SoundFont::read(&mut &b"not a soundfont"[..]).is_err());
}

#[test]
fn program_changes_pick_the_sound_and_channel_ten_plays_drums() {
    let sine = played(gm(), &[on(0, 69)]);
    let square = played(gm(), &[program(0, 1), on(0, 69)]);
    let drums = played(gm(), &[program(9, 0), on(9, 38)]);
    assert!(rms(&sine) > 0.01);
    assert!(
        (crest(&sine[1_000..]) - 1.41).abs() < 0.15,
        "{}",
        crest(&sine[1_000..])
    );
    assert!(
        crest(&square[1_000..]) < 1.35,
        "{}",
        crest(&square[1_000..])
    );
    // Noise, not a tone: far more sign changes than the 88 of 441 Hz here.
    let crossings = drums.windows(2).filter(|w| w[0] * w[1] < 0.0).count();
    assert!(crossings > 250, "{crossings}");
}

#[test]
fn a_fixed_preset_ignores_channels_and_program_changes() {
    let fixed =
        |bank, prog| SoundFontSynth::with_preset(&font(), RATE, &params(), bank, prog).unwrap();
    let square = played(gm(), &[program(0, 1), on(0, 69)]);
    assert_eq!(
        played(fixed(0, 1), &[program(3, 0), on(3, 69)]),
        square,
        "the program change was not ignored"
    );
    let drums = played(gm(), &[on(9, 38)]);
    assert_eq!(played(fixed(DRUM_BANK, 0), &[on(0, 38)]), drums);
}

#[test]
fn released_and_silenced_notes_die_away_even_with_the_pedal_down() {
    let pedal = MidiMessage::ControlChange {
        channel: 0,
        controller: 64,
        value: 127,
    };
    for stop in [true, false] {
        let mut s = gm();
        s.event(on(0, 69));
        if stop {
            s.event(pedal);
            s.all_notes_off();
        } else {
            s.event(MidiMessage::NoteOff {
                channel: 0,
                key: 69,
                velocity: 0,
            });
        }
        render(&mut s, RATE as usize, 512);
        assert!(rms(&render(&mut s, 4_410, 512)) < 1e-4);
    }
}

#[test]
fn output_does_not_depend_on_the_block_size() {
    let out = |block| {
        let mut s = SoundFontSynth::new(&font(), RATE, &SoundFontParams::default()).unwrap();
        s.event(on(0, 69));
        let mut a = render(&mut s, 1_000, block);
        s.event(on(9, 38));
        a.extend(render(&mut s, 5_000, block));
        a
    };
    assert_eq!(out(64), out(1_500));
    assert_eq!(out(7), out(480));
}

#[test]
fn a_drum_hit_renders_to_a_clip() {
    let bytes = mm_testing::sf2::tiny();
    let font = mm_synth::SoundFont::read(&mut bytes.as_slice()).unwrap();
    let hit = font.drum_hit(0, 38, 48_000).unwrap();
    assert_eq!(hit.sample_rate, 48_000);
    assert_eq!(hit.l.len(), hit.r.len());
    assert!(!hit.l.is_empty() && hit.l.len() <= 4 * 48_000 + 512);
    assert!(hit.l.iter().any(|v| v.abs() > 0.01));
    let again = font.clone().drum_hit(0, 38, 48_000).unwrap();
    assert!(std::sync::Arc::ptr_eq(&hit, &again));
}
