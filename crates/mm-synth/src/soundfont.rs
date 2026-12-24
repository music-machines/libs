//! SoundFont 2 (`.sf2`) playback: sampled instruments, General MIDI programs and
//! the drum kit on channel 10. The synthesis is `rustysynth`.

use std::collections::HashMap;
use std::fmt;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex};

use mm_midi::{Instrument, MidiMessage};
use rustysynth::{Synthesizer, SynthesizerSettings};

/// The bank SoundFonts keep drum kits in.
pub const DRUM_BANK: u16 = 128;
/// MIDI channel 10, counted from zero: the General MIDI drum channel.
pub const DRUM_CHANNEL: u8 = 9;

/// Why a SoundFont could not be loaded or played.
#[derive(Debug)]
pub struct SoundFontError(String);

impl fmt::Display for SoundFontError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SoundFontError {}

/// One sound a SoundFont offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preset {
    /// 0 to 127 for melodic sounds, [`DRUM_BANK`] for drum kits.
    pub bank: u16,
    /// The MIDI program number, from zero.
    pub program: u8,
    pub name: String,
}

/// A loaded SoundFont. Cloning is cheap: instruments share the samples.
#[derive(Clone)]
pub struct SoundFont(Arc<rustysynth::SoundFont>, Arc<Mutex<Hits>>);

/// Drum hits already rendered, by program, key and sample rate.
type Hits = HashMap<(u8, u8, u32), Arc<mm_core::AudioClip>>;

impl SoundFont {
    pub fn read(reader: &mut impl Read) -> Result<Self, SoundFontError> {
        let font = rustysynth::SoundFont::new(reader)
            .map_err(|e| SoundFontError(format!("not a usable SoundFont: {e}")))?;
        Ok(Self(Arc::new(font), Arc::default()))
    }

    /// Load a file, all of it, into memory.
    pub fn load(path: &Path) -> Result<Self, SoundFontError> {
        let file = std::fs::File::open(path)
            .map_err(|e| SoundFontError(format!("cannot read {}: {e}", path.display())))?;
        Self::read(&mut std::io::BufReader::new(file))
    }

    /// Every preset, by bank and then program.
    pub fn presets(&self) -> Vec<Preset> {
        let mut out: Vec<Preset> = self
            .0
            .get_presets()
            .iter()
            .filter_map(|p| {
                Some(Preset {
                    bank: u16::try_from(p.get_bank_number()).ok()?,
                    program: u8::try_from(p.get_patch_number()).ok()?,
                    name: p.get_name().trim().to_string(),
                })
            })
            .collect();
        out.sort_by_key(|p| (p.bank, p.program));
        out
    }

    /// Bytes of sample data held in memory.
    /// One hit of the drum kit `program`, rendered dry at full velocity: the
    /// sound of `key` until it has died away, or four seconds of it. For use
    /// as a [`Pad`](crate::Pad)'s sample. The first call for a hit allocates
    /// and takes a while; the font and its clones remember the result.
    pub fn drum_hit(
        &self,
        program: u8,
        key: u8,
        sample_rate: u32,
    ) -> Result<Arc<mm_core::AudioClip>, SoundFontError> {
        let id = (program, key, sample_rate);
        let cache = || {
            self.1
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        };
        if let Some(hit) = cache().get(&id) {
            return Ok(hit.clone());
        }
        let hit = Arc::new(self.render_hit(program, key, sample_rate)?);
        cache().insert(id, hit.clone());
        Ok(hit)
    }

    fn render_hit(
        &self,
        program: u8,
        key: u8,
        sample_rate: u32,
    ) -> Result<mm_core::AudioClip, SoundFontError> {
        const BLOCK: usize = 512;
        let params = SoundFontParams {
            polyphony: 16,
            effects: false,
            ..SoundFontParams::default()
        };
        let mut synth =
            SoundFontSynth::with_preset(self, sample_rate, &params, DRUM_BANK, program)?;
        synth.event(MidiMessage::NoteOn {
            channel: DRUM_CHANNEL,
            key,
            velocity: 127,
        });
        let max = sample_rate as usize * 4;
        let (mut l, mut r) = (Vec::new(), Vec::new());
        let mut loud_until = 0;
        while l.len() < max {
            let start = l.len();
            l.resize(start + BLOCK, 0.0);
            r.resize(start + BLOCK, 0.0);
            synth.render(&mut l[start..], &mut r[start..]);
            for i in start..l.len() {
                if l[i].abs().max(r[i].abs()) > 1e-4 {
                    loud_until = i + 1;
                }
            }
            // A tenth of a second of near silence: it is over.
            if l.len() - loud_until > sample_rate as usize / 10 {
                break;
            }
        }
        l.truncate(loud_until);
        r.truncate(loud_until);
        Ok(mm_core::AudioClip { sample_rate, l, r })
    }

    pub fn sample_bytes(&self) -> usize {
        std::mem::size_of_val(self.0.get_wave_data())
    }
}

/// How a [`SoundFontSynth`] is set up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SoundFontParams {
    /// Most voices sounding at once (8 to 256); the quietest is taken over.
    pub polyphony: usize,
    /// Output level, linear.
    pub gain: f32,
    /// The SoundFont's reverb and chorus sends.
    pub effects: bool,
}

impl Default for SoundFontParams {
    fn default() -> Self {
        Self {
            polyphony: 128,
            gain: 0.5,
            effects: true,
        }
    }
}

const SCRATCH: usize = 512;

/// A SoundFont as an [`Instrument`]. Everything is allocated when it is built;
/// playing never allocates, locks or blocks.
///
/// [`new`](Self::new) is a General MIDI synth: all 16 channels, program changes
/// honoured and drums on channel 10. [`with_preset`](Self::with_preset) is one
/// sound, whatever channel or program the events name.
pub struct SoundFontSynth {
    synth: Synthesizer,
    /// The channel every message goes to, for a fixed preset.
    fixed: Option<u8>,
    l: [f32; SCRATCH],
    r: [f32; SCRATCH],
}

impl SoundFontSynth {
    pub fn new(
        font: &SoundFont,
        sample_rate: u32,
        params: &SoundFontParams,
    ) -> Result<Self, SoundFontError> {
        let mut settings = SynthesizerSettings::new(
            i32::try_from(sample_rate).map_err(|_| SoundFontError("bad sample rate".into()))?,
        );
        settings.maximum_polyphony = params.polyphony.clamp(8, 256);
        settings.enable_reverb_and_chorus = params.effects;
        let mut synth = Synthesizer::new(&font.0, &settings)
            .map_err(|e| SoundFontError(format!("cannot play the SoundFont: {e}")))?;
        synth.set_master_volume(params.gain.clamp(0.0, 4.0));
        Ok(Self {
            synth,
            fixed: None,
            l: [0.0; SCRATCH],
            r: [0.0; SCRATCH],
        })
    }

    /// One preset. A missing one falls back to the same program in bank 0, or
    /// the standard drum kit.
    pub fn with_preset(
        font: &SoundFont,
        sample_rate: u32,
        params: &SoundFontParams,
        bank: u16,
        program: u8,
    ) -> Result<Self, SoundFontError> {
        let mut this = Self::new(font, sample_rate, params)?;
        let channel = if bank >= DRUM_BANK { DRUM_CHANNEL } else { 0 };
        if bank < DRUM_BANK {
            this.send(channel, 0xb0, 0, i32::from(bank));
        }
        this.send(channel, 0xc0, i32::from(program & 0x7f), 0);
        this.fixed = Some(channel);
        Ok(this)
    }

    fn send(&mut self, channel: u8, command: i32, a: i32, b: i32) {
        self.synth
            .process_midi_message(i32::from(channel), command, a, b);
    }
}

impl Instrument for SoundFontSynth {
    fn event(&mut self, msg: MidiMessage) {
        let to = |channel: u8| self.fixed.unwrap_or(channel);
        match msg {
            MidiMessage::NoteOn {
                channel,
                key,
                velocity,
            } => self.send(to(channel), 0x90, key.into(), velocity.into()),
            MidiMessage::NoteOff { channel, key, .. } => {
                self.send(to(channel), 0x80, key.into(), 0)
            }
            MidiMessage::ControlChange {
                channel,
                controller,
                value,
            } => {
                // A fixed preset keeps its bank.
                if self.fixed.is_none() || !matches!(controller, 0 | 32) {
                    self.send(to(channel), 0xb0, controller.into(), value.into());
                }
            }
            MidiMessage::ProgramChange { channel, program } => {
                if self.fixed.is_none() {
                    self.send(channel, 0xc0, program.into(), 0);
                }
            }
            MidiMessage::PitchBend { channel, value } => {
                let v = (i32::from(value) + 8192).clamp(0, 16383);
                self.send(to(channel), 0xe0, v & 0x7f, v >> 7);
            }
            MidiMessage::ChannelPressure { channel, value } => {
                self.send(to(channel), 0xd0, value.into(), 0)
            }
            MidiMessage::PolyPressure {
                channel,
                key,
                value,
            } => self.send(to(channel), 0xa0, key.into(), value.into()),
        }
    }

    fn render(&mut self, l: &mut [f32], r: &mut [f32]) {
        for (l, r) in l.chunks_mut(SCRATCH).zip(r.chunks_mut(SCRATCH)) {
            let n = l.len().min(r.len());
            self.synth.render(&mut self.l[..n], &mut self.r[..n]);
            for i in 0..n {
                l[i] += self.l[i];
                r[i] += self.r[i];
            }
        }
    }

    fn all_notes_off(&mut self) {
        // Lift the pedals first, or held notes ignore the release.
        self.synth.reset_all_controllers();
        self.synth.note_off_all(false);
    }
}
