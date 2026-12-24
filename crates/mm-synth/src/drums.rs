//! A drum machine: one-shot samples on pads, each pad on its own key.

use std::sync::Arc;

use mm_core::AudioClip;
use mm_midi::{Instrument, MidiMessage};

use crate::voices::{pan_gains, ChannelState};

/// One sample that plays from the start whenever its key goes down. Pads on the
/// same key are layers of one sound: a hit starts every one whose velocities
/// cover it.
#[derive(Clone)]
pub struct Pad {
    pub key: u8,
    pub sample: Arc<AudioClip>,
    /// Level of the pad, where 1 leaves the sample as it is.
    pub gain: f32,
    /// -1 (left) to 1 (right). At 0 both channels pass unchanged.
    pub pan: f32,
    /// Semitones up or down, by playing the sample faster or slower.
    pub tune: f32,
    /// Pads sharing a group other than 0 cut each other off, as an open and a
    /// closed hi-hat do.
    pub choke: u8,
    /// The softest and hardest hit that plays it, 1 to 127.
    pub vel_lo: u8,
    pub vel_hi: u8,
    /// Seconds after the hit that the sample starts.
    pub delay: f32,
}

impl Pad {
    pub fn new(key: u8, sample: Arc<AudioClip>) -> Self {
        Self {
            key,
            sample,
            gain: 1.0,
            pan: 0.0,
            tune: 0.0,
            choke: 0,
            vel_lo: 1,
            vel_hi: 127,
            delay: 0.0,
        }
    }
}

/// How long a cut-off hit takes to fade out, so it does not click.
const FADE_SECS: f32 = 0.004;
const VOICES: usize = 64;

#[derive(Clone, Copy)]
struct Voice {
    active: bool,
    pad: usize,
    /// Frames still to pass before it starts.
    wait: u32,
    pos: f64,
    step: f64,
    gain_l: f32,
    gain_r: f32,
    /// 1 while the hit plays, falling to 0 once it has been cut off.
    fade: f32,
    fading: bool,
    age: u64,
}

const IDLE: Voice = Voice {
    active: false,
    pad: 0,
    wait: 0,
    pos: 0.0,
    step: 1.0,
    gain_l: 0.0,
    gain_r: 0.0,
    fade: 1.0,
    fading: false,
    age: 0,
};

/// Plays [`Pad`]s. Note-offs are ignored: a hit rings to the end of its sample
/// unless the same pad or another in its choke group is hit again. Allocates
/// only in [`DrumMachine::new`].
pub struct DrumMachine {
    pads: Vec<Pad>,
    gain: f32,
    sample_rate: f64,
    voices: [Voice; VOICES],
    channels: ChannelState,
    fade_step: f32,
    counter: u64,
}

impl DrumMachine {
    pub fn new(pads: Vec<Pad>, gain: f32, sample_rate: u32) -> Self {
        Self {
            pads,
            gain,
            sample_rate: f64::from(sample_rate),
            voices: [IDLE; VOICES],
            channels: ChannelState::default(),
            fade_step: 1.0 / (FADE_SECS * sample_rate as f32).max(1.0),
            counter: 0,
        }
    }

    pub fn active_voices(&self) -> usize {
        self.voices.iter().filter(|v| v.active).count()
    }

    fn note_on(&mut self, channel: u8, key: u8, velocity: u8) {
        if !self.pads.iter().any(|p| p.key == key) {
            return;
        }
        // Whatever this key or its choke groups still sound is cut off, before
        // any of the new layers starts.
        for v in self.voices.iter_mut().filter(|v| v.active) {
            let old = &self.pads[v.pad];
            let choked = old.choke != 0
                && self
                    .pads
                    .iter()
                    .any(|p| p.key == key && p.choke == old.choke);
            if old.key == key || choked {
                v.fading = true;
            }
        }
        for index in 0..self.pads.len() {
            let p = &self.pads[index];
            if p.key == key && (p.vel_lo..=p.vel_hi).contains(&velocity) {
                self.start(index, channel, velocity);
            }
        }
    }

    fn start(&mut self, index: usize, channel: u8, velocity: u8) {
        let pad = &self.pads[index];
        // A free voice, or else the oldest, preferring ones already fading.
        let slot = (0..VOICES)
            .min_by_key(|&i| {
                let v = &self.voices[i];
                (v.active, !v.fading, v.age)
            })
            .unwrap_or(0);
        self.counter += 1;
        let c = usize::from(channel & 15);
        let (pl, pr) = pan_gains((pad.pan + self.channels.pan[c]).clamp(-1.0, 1.0));
        let g = f32::from(velocity) / 127.0
            * self.gain
            * pad.gain
            * self.channels.volume[c]
            * std::f32::consts::SQRT_2;
        self.voices[slot] = Voice {
            active: true,
            pad: index,
            wait: (f64::from(pad.delay.max(0.0)) * self.sample_rate).round() as u32,
            pos: 0.0,
            step: (f64::from(pad.tune) / 12.0).exp2() * f64::from(pad.sample.sample_rate)
                / self.sample_rate,
            gain_l: g * pl,
            gain_r: g * pr,
            fade: 1.0,
            fading: false,
            age: self.counter,
        };
    }
}

impl Instrument for DrumMachine {
    fn event(&mut self, msg: MidiMessage) {
        match msg {
            MidiMessage::NoteOn {
                channel,
                key,
                velocity,
            } if velocity > 0 => self.note_on(channel, key, velocity),
            MidiMessage::ControlChange {
                channel,
                controller,
                value,
            } => match controller {
                120 => self.voices = [IDLE; VOICES],
                123 => self.all_notes_off(),
                _ => {
                    self.channels.control(channel, controller, value);
                }
            },
            _ => {}
        }
    }

    fn render(&mut self, l: &mut [f32], r: &mut [f32]) {
        let frames = l.len().min(r.len());
        for v in self.voices.iter_mut().filter(|v| v.active) {
            let s = &*self.pads[v.pad].sample;
            let len = s.l.len().min(s.r.len());
            // A layer cut off before it started never does.
            if v.wait > 0 && v.fading {
                v.active = false;
                continue;
            }
            let start = (v.wait as usize).min(frames);
            v.wait -= start as u32;
            for i in start..frames {
                let p = v.pos as usize;
                if p >= len {
                    v.active = false;
                    break;
                }
                // Past the last sample the hit interpolates towards silence.
                let at = |x: &[f32], i: usize| if i < len { x[i] } else { 0.0 };
                let f = (v.pos - p as f64) as f32;
                let sl = s.l[p] + (at(&s.l, p + 1) - s.l[p]) * f;
                let sr = s.r[p] + (at(&s.r, p + 1) - s.r[p]) * f;
                l[i] += sl * v.gain_l * v.fade;
                r[i] += sr * v.gain_r * v.fade;
                v.pos += v.step;
                if v.fading {
                    v.fade -= self.fade_step;
                    if v.fade <= 0.0 {
                        v.active = false;
                        break;
                    }
                }
            }
        }
    }

    /// Stopping playback fades out whatever is ringing.
    fn all_notes_off(&mut self) {
        for v in &mut self.voices {
            v.fading = v.active;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;

    fn flat(value: f32, frames: usize) -> Arc<AudioClip> {
        Arc::new(AudioClip {
            sample_rate: SR,
            l: vec![value; frames],
            r: vec![value; frames],
        })
    }

    fn hit(d: &mut DrumMachine, key: u8, velocity: u8) {
        d.event(MidiMessage::NoteOn {
            channel: 0,
            key,
            velocity,
        });
    }

    fn run(d: &mut DrumMachine, frames: usize) -> (Vec<f32>, Vec<f32>) {
        let (mut l, mut r) = (vec![0.0; frames], vec![0.0; frames]);
        d.render(&mut l, &mut r);
        (l, r)
    }

    #[test]
    fn a_pad_plays_its_sample_to_the_end_whatever_the_key_does() {
        let mut d = DrumMachine::new(vec![Pad::new(36, flat(0.5, 1000))], 1.0, SR);
        hit(&mut d, 36, 127);
        d.event(MidiMessage::NoteOff {
            channel: 0,
            key: 36,
            velocity: 0,
        });
        let (l, r) = run(&mut d, 1200);
        assert!((l[999] - 0.5).abs() < 1e-5 && (r[999] - 0.5).abs() < 1e-5);
        assert_eq!(l[1100], 0.0);
        assert_eq!(d.active_voices(), 0);
    }

    #[test]
    fn keys_choose_pads_and_other_keys_are_silent() {
        let pads = vec![Pad::new(36, flat(0.2, 100)), Pad::new(38, flat(0.4, 100))];
        let mut d = DrumMachine::new(pads, 1.0, SR);
        hit(&mut d, 38, 127);
        assert!((run(&mut d, 101).0[50] - 0.4).abs() < 1e-5);
        hit(&mut d, 40, 127);
        assert_eq!(d.active_voices(), 0);
    }

    #[test]
    fn velocity_level_and_pan() {
        let mut pad = Pad::new(36, flat(0.5, 1000));
        pad.gain = 0.5;
        pad.pan = -1.0;
        let mut d = DrumMachine::new(vec![pad], 1.0, SR);
        hit(&mut d, 36, 127);
        let (l, r) = run(&mut d, 10);
        assert!((l[5] - 0.25 * std::f32::consts::SQRT_2).abs() < 1e-5);
        assert!(r[5].abs() < 1e-6);

        let mut d = DrumMachine::new(vec![Pad::new(36, flat(0.5, 1000))], 1.0, SR);
        hit(&mut d, 36, 64);
        assert!((run(&mut d, 10).0[5] - 0.5 * 64.0 / 127.0).abs() < 1e-5);
    }

    #[test]
    fn tuning_up_an_octave_halves_the_length() {
        let mut pad = Pad::new(36, flat(0.5, 1000));
        pad.tune = 12.0;
        let mut d = DrumMachine::new(vec![pad], 1.0, SR);
        hit(&mut d, 36, 127);
        let (l, _) = run(&mut d, 1000);
        assert!(l[498] > 0.4);
        assert_eq!(l[501], 0.0);
    }

    #[test]
    fn a_choke_group_cuts_the_other_pad_off_with_a_short_fade() {
        let mut open = Pad::new(46, flat(0.5, 48_000));
        open.choke = 1;
        let mut closed = Pad::new(42, flat(0.0, 48_000));
        closed.choke = 1;
        let mut d = DrumMachine::new(vec![open, closed], 1.0, SR);
        hit(&mut d, 46, 127);
        run(&mut d, 1000);
        hit(&mut d, 42, 127);
        let (l, _) = run(&mut d, 1000);
        assert!(l[0] > 0.45);
        assert!((l[96] - 0.25).abs() < 0.02, "{}", l[96]);
        assert_eq!(l[250], 0.0);
    }

    #[test]
    fn pads_in_no_group_ring_together() {
        let pads = vec![Pad::new(36, flat(0.2, 1000)), Pad::new(38, flat(0.3, 1000))];
        let mut d = DrumMachine::new(pads, 1.0, SR);
        hit(&mut d, 36, 127);
        hit(&mut d, 38, 127);
        assert!((run(&mut d, 600).0[500] - 0.5).abs() < 1e-5);
    }

    #[test]
    fn hitting_a_pad_again_replaces_its_own_hit() {
        let mut d = DrumMachine::new(vec![Pad::new(36, flat(0.5, 48_000))], 1.0, SR);
        hit(&mut d, 36, 127);
        run(&mut d, 1000);
        hit(&mut d, 36, 127);
        run(&mut d, 1000);
        assert_eq!(d.active_voices(), 1);
    }

    #[test]
    fn output_does_not_depend_on_the_block_size() {
        let make = || {
            let mut pad = Pad::new(36, flat(0.5, 5000));
            pad.tune = -3.3;
            let mut d = DrumMachine::new(vec![pad], 0.8, SR);
            hit(&mut d, 36, 100);
            d
        };
        let whole = run(&mut make(), 8192);
        let mut d = make();
        let mut split = (Vec::new(), Vec::new());
        for _ in 0..128 {
            let (l, r) = run(&mut d, 64);
            split.0.extend(l);
            split.1.extend(r);
        }
        assert_eq!(whole, split);
    }

    #[test]
    fn pads_on_one_key_are_layers_with_velocities_and_delays() {
        let mut soft = Pad::new(36, flat(0.1, 1_000));
        soft.vel_hi = 63;
        let mut hard = Pad::new(36, flat(0.2, 1_000));
        hard.vel_lo = 64;
        let mut tail = Pad::new(36, flat(0.3, 1_000));
        tail.delay = 0.01;
        let hit = |velocity: u8| {
            let mut d = DrumMachine::new(vec![soft.clone(), hard.clone(), tail.clone()], 1.0, SR);
            d.event(MidiMessage::NoteOn {
                channel: 0,
                key: 36,
                velocity,
            });
            let (mut l, mut r) = (vec![0.0; 2_000], vec![0.0; 2_000]);
            // Uneven blocks, one of them ending inside the delay.
            for (a, b) in [(0, 100), (100, 700), (700, 2_000)] {
                d.render(&mut l[a..b], &mut r[a..b]);
            }
            let v = f32::from(velocity) / 127.0;
            (l[10] / v, l[479] / v, l[480] / v, l[1_200] / v)
        };
        let near = |a: f32, b: f32| assert!((a - b).abs() < 1e-4, "{a} {b}");
        let (early, before, after, late) = hit(32);
        near(early, 0.1);
        near(before, 0.1);
        near(after, 0.4);
        near(late, 0.3);
        near(hit(127).0, 0.2);
    }

    #[test]
    fn a_layer_still_waiting_is_cut_off_with_its_pad() {
        let mut late = Pad::new(36, flat(0.5, 1_000));
        late.delay = 0.01;
        let mut d = DrumMachine::new(vec![late], 1.0, SR);
        d.event(MidiMessage::NoteOn {
            channel: 0,
            key: 36,
            velocity: 127,
        });
        d.all_notes_off();
        let (mut l, mut r) = (vec![0.0; 2_000], vec![0.0; 2_000]);
        d.render(&mut l, &mut r);
        assert!(l.iter().all(|&s| s == 0.0));
        assert_eq!(d.active_voices(), 0);
    }
}
