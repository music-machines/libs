//! Instruments for [`mm-midi`](../mm_midi/index.html): a polyphonic subtractive
//! synthesizer and a sampler.
//!
//! Both implement [`mm_midi::Instrument`], so put one in a
//! [`mm_midi::MidiNode`] to play it in a render graph. Voices are allocated
//! when the instrument is built; playing never allocates, locks or blocks.
//! Builds for `wasm32-unknown-unknown`.

mod env;
mod sampler;
mod synth;
mod voices;

pub use env::{AdsrParams, EnvCoefs, Envelope};
pub use sampler::{Sampler, SamplerParams, Zone};
pub use synth::{Synth, SynthParams, Waveform};

// Compiles the README's Rust examples as part of `cargo test`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
