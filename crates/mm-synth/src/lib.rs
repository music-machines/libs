//! Instruments for [`mm-midi`](../mm_midi/index.html): a polyphonic subtractive
//! synthesizer, a sampler and SoundFont (SF2) playback.
//!
//! All implement [`mm_midi::Instrument`], so put one in a
//! [`mm_midi::MidiNode`] to play it in a render graph. Voices are allocated
//! when the instrument is built; playing never allocates, locks or blocks.
//! Builds for `wasm32-unknown-unknown`.

mod drums;
mod env;
mod native;
mod sampler;
mod soundfont;
mod synth;
mod voices;

pub use drums::{DrumMachine, Pad};
pub use env::{AdsrParams, EnvCoefs, Envelope};
pub use native::{
    factory_presets, ArpHint, FactoryPreset, NativeInstrument, NativeKind, ParamCurve, ParamSpec,
    Patch, Prism, MAX_PARAMS,
};
pub use sampler::{Sampler, SamplerParams, Tail, Zone, ZoneFilter, ZoneFilterKind, ZoneLfo};
pub use soundfont::{
    Preset, SoundFont, SoundFontError, SoundFontParams, SoundFontSynth, DRUM_BANK, DRUM_CHANNEL,
};
pub use synth::{Synth, SynthParams, Waveform};

// Compiles the README's Rust examples as part of `cargo test`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
