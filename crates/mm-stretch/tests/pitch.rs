//! Pitch following and retuning, checked on generated audio.

use mm_stretch::{retune, retune_to, track_pitch, Cancelled, PitchTrack, Retune};

const RATE: u32 = 48_000;

fn hz(midi: f64) -> f64 {
    440.0 * 2f64.powf((midi - 69.0) / 12.0)
}

/// A voice-like tone: a few harmonics, following `midi` (by time in seconds).
/// `None` is silence.
fn sing(secs: f64, midi: impl Fn(f64) -> Option<f64>) -> Vec<f32> {
    let mut phase = 0.0f64;
    (0..(secs * f64::from(RATE)) as usize)
        .map(|i| {
            let t = i as f64 / f64::from(RATE);
            let Some(note) = midi(t) else { return 0.0 };
            phase += std::f64::consts::TAU * hz(note) / f64::from(RATE);
            (0.4 * phase.sin() + 0.2 * (2.0 * phase).sin() + 0.1 * (3.0 * phase).sin()) as f32
        })
        .collect()
}

fn follow(audio: &[f32]) -> PitchTrack {
    track_pitch(&[audio], RATE, &mut |_| true).unwrap()
}

/// The middle pitch between two times.
fn pitch_between(track: &PitchTrack, from: f64, to: f64) -> f32 {
    let mut p: Vec<f32> = track.pitch[(from * 100.0) as usize..(to * 100.0) as usize]
        .iter()
        .copied()
        .filter(|p| !p.is_nan())
        .collect();
    p.sort_by(f32::total_cmp);
    p[p.len() / 2]
}

fn tune(audio: &[f32], track: &PitchTrack, edits: &[Retune]) -> Vec<f32> {
    let shifts = track.shifts(edits);
    retune(&[audio], RATE, track, &shifts, &mut |_| true)
        .unwrap()
        .remove(0)
}

fn edit(from: usize, to: usize, semitones: f32) -> Retune {
    Retune {
        semitones,
        ..Retune::of(from, to)
    }
}

fn rms(audio: &[f32]) -> f32 {
    (audio.iter().map(|x| x * x).sum::<f32>() / audio.len() as f32).sqrt()
}

#[test]
fn notes_are_found_with_their_pitches() {
    let audio = sing(2.0, |t| match t {
        t if t < 0.5 => Some(57.0),
        t if t < 0.9 => Some(61.3),
        t if t < 1.2 => None,
        _ => Some(64.0),
    });
    let notes = follow(&audio).notes();
    assert_eq!(notes.len(), 3, "{notes:?}");
    for (note, (from, to, pitch)) in
        notes
            .iter()
            .zip([(0, 50, 57.0), (50, 90, 61.3), (120, 200, 64.0)])
    {
        assert!((note.pitch - pitch).abs() < 0.1, "{notes:?}");
        assert!(note.from.abs_diff(from) <= 6, "{notes:?}");
        assert!(note.to.abs_diff(to) <= 6, "{notes:?}");
    }
}

#[test]
fn noise_and_silence_have_no_notes() {
    let mut seed = 5u32;
    let noise: Vec<f32> = (0..RATE)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed as f32 / u32::MAX as f32 - 0.5) * 0.5
        })
        .collect();
    assert_eq!(follow(&noise).notes(), []);
    assert_eq!(follow(&vec![0.0; RATE as usize]).notes(), []);
    assert_eq!(follow(&[]).notes(), []);
}

#[test]
fn a_note_is_moved_and_the_rest_left_alone() {
    let audio = sing(1.5, |t| Some(if t < 0.75 { 60.0 } else { 67.0 }));
    let track = follow(&audio);
    let notes = track.notes();
    assert_eq!(notes.len(), 2, "{notes:?}");
    for shift in [-5.0f32, 3.0, 12.0] {
        let out = tune(&audio, &track, &[edit(notes[1].from, notes[1].to, shift)]);
        assert_eq!(out.len(), audio.len());
        let after = follow(&out);
        let got = pitch_between(&after, 0.85, 1.4);
        assert!((got - (67.0 + shift)).abs() < 0.15, "{shift}: {got}");
        assert!((pitch_between(&after, 0.1, 0.65) - 60.0).abs() < 0.1);
        let loud = rms(&out[48_000..66_000]) / rms(&audio[48_000..66_000]);
        // The formants stay, so a note moved far reads other parts of the
        // envelope: some change of level is to be expected.
        assert!((0.35..1.6).contains(&loud), "{shift}: {loud}");
    }
}

#[test]
fn nothing_moved_is_the_input() {
    let audio = sing(1.0, |_| Some(62.0));
    let track = follow(&audio);
    assert_eq!(tune(&audio, &track, &[]), audio);
    assert_eq!(tune(&audio, &track, &[edit(0, 100, 0.0)]), audio);
}

#[test]
fn drift_is_taken_out_and_vibrato_kept() {
    // Slides up from 59.6 to 60.4 with a six hertz wobble of a third of a semitone.
    let audio = sing(2.0, |t| {
        Some(59.6 + 0.4 * t + 0.33 * (std::f64::consts::TAU * 6.0 * t).sin())
    });
    let track = follow(&audio);
    let spread = |track: &PitchTrack, from: f64| {
        let part = &track.pitch[(from * 100.0) as usize..(from * 100.0) as usize + 33];
        let max = part.iter().copied().fold(f32::MIN, f32::max);
        let min = part.iter().copied().fold(f32::MAX, f32::min);
        ((max + min) / 2.0, max - min)
    };
    let all = |drift, vibrato| {
        let e = Retune {
            drift,
            vibrato,
            ..edit(0, track.pitch.len(), 0.0)
        };
        follow(&tune(&audio, &track, &[e]))
    };
    let flat = all(1.0, 1.0);
    let (early, late) = (spread(&flat, 0.3).0, spread(&flat, 1.4).0);
    assert!((early - late).abs() < 0.15, "{early} {late}");
    assert!(spread(&flat, 0.8).1 > 0.4, "the vibrato went too");

    let still = all(0.0, 0.0);
    assert!(spread(&still, 0.8).1 < 0.3, "{}", spread(&still, 0.8).1);
    assert!(spread(&still, 1.4).0 - spread(&still, 0.3).0 > 0.3);
}

#[test]
fn it_can_be_cancelled() {
    let audio = sing(1.0, |_| Some(60.0));
    assert_eq!(track_pitch(&[&audio], RATE, &mut |_| false), Err(Cancelled));
    let track = follow(&audio);
    let shifts = track.shifts(&[edit(0, 100, 2.0)]);
    assert_eq!(
        retune(&[&audio], RATE, &track, &shifts, &mut |_| false),
        Err(Cancelled)
    );
}

fn apply(audio: &[f32], track: &PitchTrack, edits: &[Retune]) -> Vec<f32> {
    let plan = track.plan(edits);
    retune_to(&[audio], RATE, track, &plan, &mut |_| true)
        .unwrap()
        .remove(0)
}

/// A voice on one note with a formant at 800 Hz: harmonics of 150 Hz, loudest
/// near it.
fn vowel(secs: f64) -> Vec<f32> {
    (0..(secs * f64::from(RATE)) as usize)
        .map(|i| {
            let t = i as f64 / f64::from(RATE);
            (1..30)
                .map(|h| {
                    let f = 150.0 * f64::from(h);
                    let level = 0.15 * (-((f - 800.0) / 250.0).powi(2)).exp() + 0.004;
                    level * (std::f64::consts::TAU * f * t).sin()
                })
                .sum::<f64>() as f32
        })
        .collect()
}

/// Where the weight of the spectrum up to 3 kHz lies, in hertz.
fn centroid(audio: &[f32]) -> f64 {
    let part = &audio[RATE as usize / 2..RATE as usize / 2 + 9600];
    let (mut sum, mut weight) = (0.0, 0.0);
    for k in 1..600 {
        let f = f64::from(k) * 5.0;
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for (i, &x) in part.iter().enumerate() {
            let w = 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / part.len() as f64).cos();
            let a = std::f64::consts::TAU * f * i as f64 / f64::from(RATE);
            re += f64::from(x) * w * a.cos();
            im += f64::from(x) * w * a.sin();
        }
        let power = re * re + im * im;
        sum += f * power;
        weight += power;
    }
    sum / weight
}

#[test]
fn formants_move_and_the_pitch_stays() {
    let audio = vowel(1.5);
    let track = follow(&audio);
    let was = pitch_between(&track, 0.3, 1.2);
    let before = centroid(&audio);
    for semitones in [-4.0f32, 4.0] {
        let e = Retune {
            formant: semitones,
            ..Retune::of(0, track.pitch.len())
        };
        let out = apply(&audio, &track, &[e]);
        let pitch = pitch_between(&follow(&out), 0.3, 1.2);
        assert!((pitch - was).abs() < 0.1, "{pitch} from {was}");
        let ratio = centroid(&out) / before;
        let want = 2f64.powf(f64::from(semitones) / 12.0);
        assert!((ratio / want - 1.0).abs() < 0.08, "{ratio} for {want}");
    }
}

#[test]
fn gain_is_for_its_note_alone() {
    let audio = sing(1.5, |_| Some(57.0));
    let track = follow(&audio);
    let e = Retune {
        gain_db: -12.0,
        ..Retune::of(50, 100)
    };
    let out = apply(&audio, &track, &[e]);
    let part = |a: &[f32], from: f64, to: f64| {
        rms(&a[(from * f64::from(RATE)) as usize..(to * f64::from(RATE)) as usize])
    };
    let ratio = part(&out, 0.6, 0.9) / part(&audio, 0.6, 0.9);
    assert!((ratio - 0.251).abs() < 0.01, "{ratio}");
    assert_eq!(out[..20_000], audio[..20_000]);
    assert!((part(&out, 1.1, 1.4) / part(&audio, 1.1, 1.4) - 1.0).abs() < 1e-3);
}

#[test]
fn a_drawn_curve_is_followed() {
    let audio = sing(2.0, |t| Some(57.0 + 0.3 * (t * 35.0).sin()));
    let track = follow(&audio);
    // Up three semitones over the note.
    let e = Retune {
        curve: vec![57.0, 60.0],
        ..Retune::of(0, 200)
    };
    let out = follow(&apply(&audio, &track, &[e]));
    for (at, want) in [(0.4, 57.6), (1.0, 58.5), (1.6, 59.4)] {
        let got = pitch_between(&out, at - 0.05, at + 0.05);
        assert!((got - want).abs() < 0.25, "{got} at {at}, not {want}");
    }
}

#[test]
fn a_glide_leaves_from_the_note_before() {
    let audio = sing(2.0, |t| Some(if t < 1.0 { 55.0 } else { 62.0 }));
    let track = follow(&audio);
    let e = Retune {
        glide: 40,
        ..Retune::of(100, 200)
    };
    let out = follow(&apply(&audio, &track, &[e]));
    let half_way = pitch_between(&out, 1.17, 1.23);
    assert!((half_way - 58.5).abs() < 0.6, "{half_way}");
    assert!((pitch_between(&out, 1.6, 1.9) - 62.0).abs() < 0.1);
    assert!((pitch_between(&out, 0.5, 0.9) - 55.0).abs() < 0.1);
}
