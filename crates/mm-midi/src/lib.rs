//! MIDI for the render graph: events and clips, tempo-aware timing, Standard
//! MIDI File import and export, and a sample-accurate scheduler node.
//!
//! The pieces:
//!
//! - [`MidiMessage`] and [`Event`]: channel messages, timed in ticks.
//! - [`MidiClip`]: a sorted list of events with a resolution (ticks per quarter).
//! - [`TempoMap`]: tick <-> frame conversion across tempo changes, exact integer
//!   arithmetic so long pieces do not drift.
//! - [`Smf`]: parse and write `.mid` files.
//! - [`sync`]: MIDI clock and timecode.
//! - [`MidiNode`]: a graph node that owns an [`Instrument`] and delivers each
//!   event at its exact frame inside a block. No allocation on the audio thread.
//!
//! Everything builds for `wasm32-unknown-unknown`.

mod clip;
mod event;
mod node;
pub mod offline;
mod smf;
pub mod sync;
mod tempo;

pub use clip::{FrameEvent, MidiClip};
pub use event::{Event, MidiMessage};
pub use node::{EventsHandle, Instrument, MidiNode};
pub use smf::{Smf, SmfError};
pub use tempo::TempoMap;

// Compiles the README's Rust examples as part of `cargo test`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
