//! Guitar and bass amplifiers, speaker cabinets and effect pedals.
//!
//! These are not copies of any product. An amplifier is a few stages of soft,
//! lopsided clipping with filters between them, a three-band tone control and a
//! power stage; a cabinet is the filtering a speaker in a box does. The curves
//! that bend the wave run at four times the sample rate, so that the harmonics
//! they make do not fold back as noise. The filters around that add no delay
//! worth reporting. Nothing allocates after `new` or in `set`.

use crate::{Biquad, FilterKind};

/// How many times faster the clipping runs.
const OVER: usize = 4;
const BUTTERWORTH_8: [f32; 4] = [0.509_795_6, 0.601_344_9, 0.899_976_2, 2.562_915_4];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AmpModel {
    /// Barely breaks up: a bright, open clean sound.
    #[default]
    Glass,
    /// Warm, mid-heavy break-up.
    Copper,
    /// Tight high gain for leads and heavy chords.
    Furnace,
    /// A deep, firm bass amplifier.
    Anchor,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CabModel {
    /// No cabinet: the amplifier straight out.
    Direct,
    /// One small speaker in an open box: boxy and forward.
    #[default]
    Parlour,
    /// Two speakers in an open box: wide and bright.
    Twin,
    /// Four speakers in a closed box: thick, with a hard top.
    Wall,
    /// A big bass cabinet.
    Cellar,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PedalKind {
    /// A mid-forward soft overdrive.
    #[default]
    Overdrive,
    /// A square, sputtering fuzz.
    Fuzz,
    /// Tape: gentle saturation with a lifted low end and a soft top.
    Tape,
    /// Fewer bits and a lower sample rate.
    Crush,
}

/// An amplifier's controls. `drive` is 0 to 1; the tone controls are in dB.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AmpSettings {
    pub model: AmpModel,
    pub cab: CabModel,
    pub drive: f32,
    pub bass_db: f32,
    pub mid_db: f32,
    pub treble_db: f32,
    pub presence_db: f32,
    pub level_db: f32,
}

/// A pedal's controls. `drive`, `tone` and `mix` are 0 to 1. For the crusher
/// `drive` takes bits away and `tone` is the sample rate that is left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PedalSettings {
    pub kind: PedalKind,
    pub drive: f32,
    pub tone: f32,
    pub level_db: f32,
    pub mix: f32,
}

fn gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// A filter that passes everything.
fn flat(sr: f32) -> Biquad {
    Biquad::new(FilterKind::Peak, 1_000.0, 1.0, 0.0, sr)
}

/// Four times the rate and back, one channel.
#[derive(Clone, Copy)]
struct Oversampler {
    up: [Biquad; 4],
    down: [Biquad; 4],
}

impl Oversampler {
    fn new(sr: f32) -> Self {
        let high = sr * OVER as f32;
        let low = |q| Biquad::new(FilterKind::LowPass, sr * 0.45, q, 0.0, high);
        Self {
            up: BUTTERWORTH_8.map(low),
            down: BUTTERWORTH_8.map(low),
        }
    }

    fn reset(&mut self) {
        self.up
            .iter_mut()
            .chain(&mut self.down)
            .for_each(Biquad::reset);
    }

    #[inline]
    fn run(&mut self, x: f32, mut shape: impl FnMut(f32) -> f32) -> f32 {
        let mut out = 0.0;
        for k in 0..OVER {
            let mut v = if k == 0 { x * OVER as f32 } else { 0.0 };
            for f in &mut self.up {
                v = f.tick(v);
            }
            v = shape(v);
            for f in &mut self.down {
                v = f.tick(v);
            }
            out = v;
        }
        out
    }
}

/// A soft clip that leans one way by `bias`, with what that offsets taken off.
/// Unity slope at rest when `bias` is 0.
#[inline]
fn tube(x: f32, bias: f32) -> f32 {
    (x + bias).tanh() - bias.tanh()
}

/// What makes one model sound like itself.
struct Voice {
    stages: usize,
    /// Gain of each stage at drive 0 and 1, in dB.
    stage_db: (f32, f32),
    /// Cut before the first stage, and between stages, in Hz.
    tight_hz: f32,
    couple_hz: f32,
    bias: f32,
    /// A fixed bump before clipping: frequency and dB.
    push: (f32, f32),
    /// The tone control's corners.
    bass_hz: f32,
    mid_hz: f32,
    treble_hz: f32,
    /// How much the output is turned down to sit near the others.
    trim_db: f32,
}

fn voice(model: AmpModel) -> Voice {
    match model {
        AmpModel::Glass => Voice {
            stages: 1,
            stage_db: (0.0, 18.0),
            tight_hz: 60.0,
            couple_hz: 30.0,
            bias: 0.1,
            push: (3_000.0, 2.0),
            bass_hz: 120.0,
            mid_hz: 500.0,
            treble_hz: 2_800.0,
            trim_db: 0.0,
        },
        AmpModel::Copper => Voice {
            stages: 2,
            stage_db: (3.0, 19.0),
            tight_hz: 100.0,
            couple_hz: 80.0,
            bias: 0.25,
            push: (800.0, 4.0),
            bass_hz: 140.0,
            mid_hz: 700.0,
            treble_hz: 2_400.0,
            trim_db: -5.0,
        },
        AmpModel::Furnace => Voice {
            stages: 3,
            stage_db: (8.0, 22.0),
            tight_hz: 160.0,
            couple_hz: 140.0,
            bias: 0.2,
            push: (1_200.0, 6.0),
            bass_hz: 110.0,
            mid_hz: 650.0,
            treble_hz: 3_200.0,
            trim_db: -9.0,
        },
        AmpModel::Anchor => Voice {
            stages: 2,
            stage_db: (0.0, 14.0),
            tight_hz: 30.0,
            couple_hz: 25.0,
            bias: 0.08,
            push: (80.0, 2.0),
            bass_hz: 80.0,
            mid_hz: 400.0,
            treble_hz: 1_800.0,
            trim_db: -2.0,
        },
    }
}

/// A cabinet's filters, up to six.
fn cabinet(model: CabModel, sr: f32) -> [Biquad; 6] {
    use FilterKind::{HighPass, LowPass, Peak};
    let f = |kind, hz: f32, q, db| Biquad::new(kind, hz.min(sr * 0.45), q, db, sr);
    // (rumble cut, box resonance, dip, bite, two falls at the top)
    let shape: [(f32, f32, f32); 6] = match model {
        CabModel::Direct => return [flat(sr); 6],
        CabModel::Parlour => [
            (110.0, 0.8, 0.0),
            (220.0, 1.2, 4.0),
            (650.0, 1.0, -2.0),
            (2_400.0, 1.4, 5.0),
            (5_000.0, 0.9, 0.0),
            (6_500.0, 0.7, 0.0),
        ],
        CabModel::Twin => [
            (85.0, 0.8, 0.0),
            (130.0, 1.0, 3.0),
            (500.0, 0.9, -3.0),
            (3_200.0, 1.2, 5.0),
            (6_000.0, 1.0, 0.0),
            (7_500.0, 0.6, 0.0),
        ],
        CabModel::Wall => [
            (75.0, 1.1, 0.0),
            (110.0, 1.3, 5.0),
            (420.0, 0.8, -4.0),
            (2_000.0, 1.0, 4.0),
            (4_500.0, 1.3, 0.0),
            (5_500.0, 0.8, 0.0),
        ],
        CabModel::Cellar => [
            (38.0, 0.9, 0.0),
            (70.0, 1.0, 4.0),
            (300.0, 0.8, -3.0),
            (1_200.0, 1.0, 2.0),
            (3_500.0, 0.8, 0.0),
            (5_000.0, 0.6, 0.0),
        ],
    };
    let kinds = [HighPass, Peak, Peak, Peak, LowPass, LowPass];
    std::array::from_fn(|i| {
        let (hz, q, db) = shape[i];
        f(kinds[i], hz, q, db)
    })
}

#[derive(Clone, Copy)]
struct AmpChannel {
    tight: Biquad,
    push: Biquad,
    couple: [Biquad; 2],
    over: Oversampler,
    tone: [Biquad; 4],
    cab: [Biquad; 6],
}

/// An amplifier and its cabinet.
pub struct Amp {
    sample_rate: f32,
    settings: AmpSettings,
    channels: [AmpChannel; 2],
    stages: usize,
    stage_gain: f32,
    bias: f32,
    output: f32,
}

impl Amp {
    pub fn new(settings: AmpSettings, sample_rate: f32) -> Self {
        let channel = AmpChannel {
            tight: flat(sample_rate),
            push: flat(sample_rate),
            couple: [flat(sample_rate); 2],
            over: Oversampler::new(sample_rate),
            tone: [flat(sample_rate); 4],
            cab: [flat(sample_rate); 6],
        };
        let mut amp = Self {
            sample_rate,
            settings,
            channels: [channel; 2],
            stages: 1,
            stage_gain: 1.0,
            bias: 0.0,
            output: 1.0,
        };
        amp.set(settings);
        amp
    }

    /// Change the controls, keeping what the filters hold.
    pub fn set(&mut self, s: AmpSettings) {
        let sr = self.sample_rate;
        let v = voice(s.model);
        let f = |kind, hz: f32, q, db| Biquad::new(kind, hz.min(sr * 0.45), q, db, sr);
        let tone = [
            f(FilterKind::LowShelf, v.bass_hz, 0.7, s.bass_db),
            f(FilterKind::Peak, v.mid_hz, 0.8, s.mid_db),
            f(FilterKind::HighShelf, v.treble_hz, 0.7, s.treble_db),
            f(FilterKind::Peak, 4_000.0, 0.7, s.presence_db),
        ];
        let tight = f(FilterKind::HighPass, v.tight_hz, 0.7, 0.0);
        let push = f(FilterKind::Peak, v.push.0, 0.7, v.push.1);
        // The couplings run at the high rate, inside the clipping.
        let couple = Biquad::new(
            FilterKind::HighPass,
            v.couple_hz,
            0.7,
            0.0,
            sr * OVER as f32,
        );
        let cab = cabinet(s.cab, sr);
        for c in &mut self.channels {
            c.tight.retune(&tight);
            c.push.retune(&push);
            c.couple.iter_mut().for_each(|x| x.retune(&couple));
            c.tone.iter_mut().zip(&tone).for_each(|(x, y)| x.retune(y));
            c.cab.iter_mut().zip(&cab).for_each(|(x, y)| x.retune(y));
        }
        let drive = s.drive.clamp(0.0, 1.0);
        self.stages = v.stages;
        self.stage_gain = gain(v.stage_db.0 + (v.stage_db.1 - v.stage_db.0) * drive);
        self.bias = v.bias;
        self.output = gain(v.trim_db + s.level_db);
        self.settings = s;
    }

    pub fn reset(&mut self) {
        for c in &mut self.channels {
            c.tight.reset();
            c.push.reset();
            c.over.reset();
            c.couple
                .iter_mut()
                .chain(&mut c.tone)
                .chain(&mut c.cab)
                .for_each(Biquad::reset);
        }
    }

    #[inline]
    pub fn tick(&mut self, l: f32, r: f32) -> (f32, f32) {
        let (stages, g, bias) = (self.stages, self.stage_gain, self.bias);
        let output = self.output;
        let cab = self.settings.cab != CabModel::Direct;
        let run = |c: &mut AmpChannel, x: f32| {
            let x = if x.is_finite() { x } else { 0.0 };
            let x = c.push.tick(c.tight.tick(x));
            let couple = &mut c.couple;
            let mut y = c.over.run(x, |mut v| {
                for s in 0..stages {
                    // Each stage turns the wave over, as a valve does, so that
                    // the lean goes the other way in the next.
                    v = -tube(v * g, bias);
                    // No coupling filter follows the last stage.
                    if let Some(filter) = couple.get_mut(s).filter(|_| s + 1 < stages) {
                        v = filter.tick(v);
                    }
                }
                v
            });
            for f in &mut c.tone {
                y = f.tick(y);
            }
            // The power stage rounds off what the tone control lifted.
            y = y.tanh();
            if cab {
                for f in &mut c.cab {
                    y = f.tick(y);
                }
            }
            y * output
        };
        let [a, b] = &mut self.channels;
        (run(a, l), run(b, r))
    }
}

#[derive(Clone, Copy)]
struct PedalChannel {
    /// Before the curve, and after it.
    before: Biquad,
    after: [Biquad; 2],
    dc: Biquad,
    over: Oversampler,
    /// The dry signal goes through the same filters, so that it lines up.
    clean: Oversampler,
    held: f32,
    phase: f32,
}

/// An effect pedal.
pub struct Pedal {
    sample_rate: f32,
    settings: PedalSettings,
    channels: [PedalChannel; 2],
    drive: f32,
    output: f32,
    /// The crusher's steps to full scale, and how much of a held sample passes
    /// in one frame.
    steps: f32,
    rate: f32,
}

impl Pedal {
    pub fn new(settings: PedalSettings, sample_rate: f32) -> Self {
        let channel = PedalChannel {
            before: flat(sample_rate),
            after: [flat(sample_rate); 2],
            dc: Biquad::new(FilterKind::HighPass, 15.0, 0.7, 0.0, sample_rate),
            over: Oversampler::new(sample_rate),
            clean: Oversampler::new(sample_rate),
            held: 0.0,
            phase: 1.0,
        };
        let mut pedal = Self {
            sample_rate,
            settings,
            channels: [channel; 2],
            drive: 1.0,
            output: 1.0,
            steps: 1.0,
            rate: 1.0,
        };
        pedal.set(settings);
        pedal
    }

    pub fn set(&mut self, s: PedalSettings) {
        let sr = self.sample_rate;
        let f = |kind, hz: f32, q, db| Biquad::new(kind, hz.min(sr * 0.45), q, db, sr);
        let drive = s.drive.clamp(0.0, 1.0);
        let tone = s.tone.clamp(0.0, 1.0);
        // The top the tone control leaves, from dull to open.
        let top = 800.0 * 15f32.powf(tone);
        let (before, after, amount) = match s.kind {
            PedalKind::Overdrive => (
                f(FilterKind::Peak, 750.0, 0.6, 8.0),
                [
                    f(FilterKind::LowPass, top, 0.7, 0.0),
                    f(FilterKind::Peak, 750.0, 0.6, -3.0),
                ],
                gain(36.0 * drive),
            ),
            PedalKind::Fuzz => (
                f(FilterKind::HighPass, 70.0, 0.7, 0.0),
                [
                    f(FilterKind::LowPass, top, 0.7, 0.0),
                    f(FilterKind::Peak, 1_000.0, 0.7, -4.0),
                ],
                gain(12.0 + 36.0 * drive),
            ),
            PedalKind::Tape => (
                f(FilterKind::HighShelf, 4_000.0, 0.7, 4.0),
                [
                    f(
                        FilterKind::HighShelf,
                        4_000.0,
                        0.7,
                        -4.0 - 6.0 * (1.0 - tone),
                    ),
                    f(FilterKind::Peak, 90.0, 0.8, 2.0),
                ],
                gain(18.0 * drive),
            ),
            PedalKind::Crush => (flat(sr), [flat(sr); 2], 1.0),
        };
        for c in &mut self.channels {
            c.before.retune(&before);
            c.after
                .iter_mut()
                .zip(&after)
                .for_each(|(x, y)| x.retune(y));
        }
        self.drive = amount;
        self.output = gain(s.level_db);
        // 16 bits with no drive, 2 at the most; the rate from all of it down
        // to a fortieth.
        self.steps = 2f32.powf(15.0 - 14.0 * drive);
        self.rate = 40f32.powf(tone - 1.0);
        self.settings = s;
    }

    pub fn reset(&mut self) {
        for c in &mut self.channels {
            c.before.reset();
            c.after.iter_mut().for_each(Biquad::reset);
            c.dc.reset();
            c.over.reset();
            c.clean.reset();
            c.held = 0.0;
            c.phase = 1.0;
        }
    }

    #[inline]
    pub fn tick(&mut self, l: f32, r: f32) -> (f32, f32) {
        let PedalSettings { kind, mix, .. } = self.settings;
        let mix = mix.clamp(0.0, 1.0);
        let (drive, output, steps, rate) = (self.drive, self.output, self.steps, self.rate);
        let run = |c: &mut PedalChannel, x: f32| {
            let x = if x.is_finite() { x } else { 0.0 };
            if kind == PedalKind::Crush {
                c.phase += rate;
                if c.phase >= 1.0 {
                    c.phase -= 1.0;
                    c.held = (x.clamp(-1.0, 1.0) * steps).round() / steps;
                }
                return x + (c.held * output - x) * mix;
            }
            let v = c.before.tick(x) * drive;
            let mut wet = c.over.run(v, |v| match kind {
                PedalKind::Overdrive => tube(v, 0.2),
                // Nearly square, leaning hard to one side.
                PedalKind::Fuzz => (tube(v * 2.0, 0.7) * 1.4).clamp(-0.8, 0.8),
                PedalKind::Tape => tube(v, 0.05),
                PedalKind::Crush => v,
            });
            wet = c.dc.tick(wet);
            for f in &mut c.after {
                wet = f.tick(wet);
            }
            let dry = c.clean.run(x, |v| v);
            dry + (wet * output - dry) * mix
        };
        let [a, b] = &mut self.channels;
        (run(a, l), run(b, r))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f32 = 48_000.0;

    fn sine(hz: f32, level: f32, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| level * (std::f32::consts::TAU * hz * i as f32 / SR).sin())
            .collect()
    }

    /// The level of one frequency in a signal, over its second half.
    fn at(x: &[f32], hz: f32) -> f32 {
        let tail = &x[x.len() / 2..];
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for (i, v) in tail.iter().enumerate() {
            let p = std::f64::consts::TAU * f64::from(hz) * i as f64 / f64::from(SR);
            re += f64::from(*v) * p.cos();
            im += f64::from(*v) * p.sin();
        }
        (2.0 * re.hypot(im) / tail.len() as f64) as f32
    }

    fn rms(x: &[f32]) -> f32 {
        let tail = &x[x.len() / 2..];
        (tail.iter().map(|v| v * v).sum::<f32>() / tail.len() as f32).sqrt()
    }

    fn amp(model: AmpModel, cab: CabModel, drive: f32) -> Amp {
        Amp::new(
            AmpSettings {
                model,
                cab,
                drive,
                bass_db: 0.0,
                mid_db: 0.0,
                treble_db: 0.0,
                presence_db: 0.0,
                level_db: 0.0,
            },
            SR,
        )
    }

    fn pedal(kind: PedalKind, drive: f32, tone: f32, mix: f32) -> Pedal {
        Pedal::new(
            PedalSettings {
                kind,
                drive,
                tone,
                level_db: 0.0,
                mix,
            },
            SR,
        )
    }

    const MODELS: [AmpModel; 4] = [
        AmpModel::Glass,
        AmpModel::Copper,
        AmpModel::Furnace,
        AmpModel::Anchor,
    ];
    const CABS: [CabModel; 5] = [
        CabModel::Direct,
        CabModel::Parlour,
        CabModel::Twin,
        CabModel::Wall,
        CabModel::Cellar,
    ];
    const PEDALS: [PedalKind; 4] = [
        PedalKind::Overdrive,
        PedalKind::Fuzz,
        PedalKind::Tape,
        PedalKind::Crush,
    ];

    #[test]
    fn every_amp_and_cabinet_stays_bounded_and_heard() {
        let x = sine(220.0, 0.5, 9_600);
        for model in MODELS {
            for cab in CABS {
                for drive in [0.0, 1.0] {
                    let mut a = amp(model, cab, drive);
                    let y: Vec<f32> = x.iter().map(|&v| a.tick(v, v).0).collect();
                    let level = rms(&y);
                    assert!(level > 0.02 && level < 1.5, "{model:?} {cab:?} {level}");
                    assert!(y.iter().all(|v| v.abs() < 4.0));
                }
            }
        }
    }

    #[test]
    fn drive_adds_harmonics_and_a_high_gain_amp_more_than_a_clean_one() {
        let x = sine(220.0, 0.2, 9_600);
        let dirt = |model, drive| {
            let mut a = amp(model, CabModel::Direct, drive);
            let y: Vec<f32> = x.iter().map(|&v| a.tick(v, v).0).collect();
            (at(&y, 660.0) + at(&y, 1_100.0)) / at(&y, 220.0)
        };
        assert!(dirt(AmpModel::Glass, 1.0) > 2.0 * dirt(AmpModel::Glass, 0.0));
        assert!(dirt(AmpModel::Furnace, 0.5) > 4.0 * dirt(AmpModel::Glass, 0.0));
    }

    #[test]
    fn a_cabinet_takes_the_top_off() {
        let x = sine(10_000.0, 0.1, 9_600);
        let top = |cab| {
            let mut a = amp(AmpModel::Glass, cab, 0.0);
            let y: Vec<f32> = x.iter().map(|&v| a.tick(v, v).0).collect();
            rms(&y)
        };
        for cab in [CabModel::Parlour, CabModel::Twin, CabModel::Wall] {
            assert!(top(cab) < 0.35 * top(CabModel::Direct), "{cab:?}");
        }
    }

    #[test]
    fn harmonics_above_the_band_do_not_fold_back() {
        // The third harmonic of 9 kHz is 27 kHz, which would fold to 21 kHz.
        let x = sine(9_000.0, 0.5, 9_600);
        let mut p = pedal(PedalKind::Overdrive, 1.0, 1.0, 1.0);
        let y: Vec<f32> = x.iter().map(|&v| p.tick(v, v).0).collect();
        assert!(
            at(&y, 21_000.0) < 0.03 * at(&y, 9_000.0),
            "{}",
            at(&y, 21_000.0)
        );
    }

    #[test]
    fn each_pedal_colours_and_a_dry_mix_leaves_the_level() {
        let x = sine(220.0, 0.3, 9_600);
        for kind in PEDALS {
            let mut p = pedal(kind, 0.7, 0.5, 1.0);
            let y: Vec<f32> = x.iter().map(|&v| p.tick(v, v).0).collect();
            assert!(
                rms(&y) > 0.05 && y.iter().all(|v| v.abs() < 3.0),
                "{kind:?}"
            );
            let away: f32 = at(&y, 660.0) + at(&y, 1_100.0) + at(&y, 440.0);
            assert!(away > 0.002, "{kind:?} {away}");
            let mut p = pedal(kind, 0.7, 0.5, 0.0);
            let y: Vec<f32> = x.iter().map(|&v| p.tick(v, v).0).collect();
            assert!(
                (at(&y, 220.0) - 0.3).abs() < 0.005,
                "{kind:?} {}",
                at(&y, 220.0)
            );
        }
    }

    #[test]
    fn the_crusher_holds_and_steps() {
        let mut p = pedal(PedalKind::Crush, 1.0, 0.0, 1.0);
        let y: Vec<f32> = sine(100.0, 0.9, 4_800)
            .iter()
            .map(|&v| p.tick(v, v).0)
            .collect();
        // Two bits: steps of a half. A fortieth of the rate: long holds.
        assert!(y.iter().all(|v| (v * 2.0).fract() == 0.0));
        assert!(y.windows(2).filter(|w| w[0] != w[1]).count() <= 4_800 / 40 + 1);
    }

    #[test]
    fn bad_samples_do_not_poison_them() {
        let mut a = amp(AmpModel::Furnace, CabModel::Wall, 1.0);
        let mut p = pedal(PedalKind::Fuzz, 1.0, 0.5, 1.0);
        for _ in 0..100 {
            a.tick(f32::NAN, f32::INFINITY);
            p.tick(f32::NAN, f32::INFINITY);
        }
        for _ in 0..100 {
            let (l, r) = a.tick(0.1, 0.1);
            assert!(l.is_finite() && r.is_finite());
            let (l, r) = p.tick(0.1, 0.1);
            assert!(l.is_finite() && r.is_finite());
        }
    }
}
