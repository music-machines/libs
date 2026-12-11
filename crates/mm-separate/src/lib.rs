//! Stem separation around a pluggable model.
//!
//! The pieces:
//!
//! - [`Separator`]: a model that turns one fixed-length stereo chunk into one chunk per stem.
//! - [`separate`]: cuts a whole clip into overlapping chunks, runs the model on each and blends the
//!   results with a triangular window (overlap-add), with progress and cancel hooks.
//! - [`stft`] and [`demucs`]: the spectrogram framing that HTDemucs-style ONNX graphs expect outside
//!   the graph, in plain Rust.
//! - `OrtSeparator` (feature `ort`): runs an HTDemucs ONNX graph with ONNX Runtime.
//!
//! Without the `ort` feature the crate has no native dependencies.

pub mod demucs;
mod pipeline;
pub mod stft;

#[cfg(feature = "ort")]
mod ort_backend;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub use anyhow::{Error, Result};
pub use pipeline::{separate, Options};

#[cfg(feature = "ort")]
pub use ort_backend::OrtSeparator;

/// One stereo block, planar. Always exactly [`ModelInfo::segment_frames`] long when handed to a model.
#[derive(Clone, Debug, PartialEq)]
pub struct StereoChunk {
    pub l: Vec<f32>,
    pub r: Vec<f32>,
}

impl StereoChunk {
    pub fn silent(frames: usize) -> Self {
        Self {
            l: vec![0.0; frames],
            r: vec![0.0; frames],
        }
    }
}

/// What a model needs and produces.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelInfo {
    /// Stem names, in the order the model outputs them.
    pub stems: Vec<String>,
    pub sample_rate: u32,
    /// Frames per call; the model rejects any other length.
    pub segment_frames: usize,
    /// The model expects the whole track to be centred and scaled to unit variance first
    /// (HTDemucs does). [`separate`] does that and undoes it on the outputs.
    pub external_normalization: bool,
}

/// A separation model.
pub trait Separator {
    fn info(&self) -> &ModelInfo;

    /// `chunk` is exactly `info().segment_frames` long. Fill one chunk per stem into `out`
    /// (`out.len() == info().stems.len()`, each already the right length).
    fn separate_chunk(&mut self, chunk: &StereoChunk, out: &mut [StereoChunk]) -> Result<()>;
}

/// Cooperative cancellation: clone it, hand one copy to [`separate`], call [`cancel`](Self::cancel)
/// from anywhere. [`separate`] stops before the next chunk.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Returned (inside the error) when [`separate`] was cancelled.
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("separation cancelled")
    }
}

impl std::error::Error for Cancelled {}
