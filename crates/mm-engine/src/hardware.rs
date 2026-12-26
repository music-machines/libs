//! Sends to hardware outputs: what a graph plays on device channels other than
//! through its output, for outboard gear and external instruments.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

use mm_graph::Buf;

/// Device channels that can be sent to.
pub const MAX_OUTPUTS: usize = 32;

/// The most frames one graph block may send; players render no more at once.
pub const MAX_SEND_BLOCK: usize = 8_192;

/// What the graph being played sends to the hardware in the block at hand.
/// Graph nodes [`add`](Self::add) into it; the player mixes it into the device
/// buffer after each block. Clones share it. Nothing here allocates or locks
/// after [`new`](Self::new), and it is meant for one audio thread.
#[derive(Clone)]
pub struct HardwareOuts(Arc<Shared>);

struct Shared {
    /// `MAX_SEND_BLOCK` samples of each channel, as float bits.
    samples: Box<[AtomicU32]>,
    /// The channels something was added to.
    used: AtomicU64,
}

impl Default for HardwareOuts {
    fn default() -> Self {
        Self::new()
    }
}

impl HardwareOuts {
    pub fn new() -> Self {
        Self(Arc::new(Shared {
            samples: (0..MAX_OUTPUTS * MAX_SEND_BLOCK)
                .map(|_| AtomicU32::new(0))
                .collect(),
            used: AtomicU64::new(0),
        }))
    }

    /// Add the first `frames` of `samples`, times `gain`, to what `channel`
    /// plays. A channel past [`MAX_OUTPUTS`] is ignored.
    pub fn add(&self, channel: usize, samples: &[f32], frames: usize, gain: f32) {
        if channel >= MAX_OUTPUTS {
            return;
        }
        let at = channel * MAX_SEND_BLOCK;
        let cells = &self.0.samples[at..at + MAX_SEND_BLOCK];
        let fresh = self.0.used.load(Ordering::Relaxed) & (1 << channel) == 0;
        for (cell, s) in cells.iter().zip(samples).take(frames) {
            let held = if fresh {
                0.0
            } else {
                f32::from_bits(cell.load(Ordering::Relaxed))
            };
            cell.store((held + s * gain).to_bits(), Ordering::Relaxed);
        }
        // What this block does not reach must not keep an earlier one.
        if fresh {
            for cell in cells.iter().skip(frames.min(samples.len())) {
                cell.store(0, Ordering::Relaxed);
            }
        }
        self.0.used.fetch_or(1 << channel, Ordering::Relaxed);
    }

    /// Add a stereo block to a pair of channels, summed if they are one.
    pub fn add_pair(&self, left: usize, right: usize, buf: &Buf, frames: usize, gain: f32) {
        if left == right {
            self.add(left, &buf.l, frames, gain * 0.5);
            self.add(right, &buf.r, frames, gain * 0.5);
        } else {
            self.add(left, &buf.l, frames, gain);
            self.add(right, &buf.r, frames, gain);
        }
    }

    /// Forget what was added.
    pub fn clear(&self) {
        self.0.used.store(0, Ordering::Relaxed);
    }

    /// Mix what was added into `frames` frames of an interleaved device buffer,
    /// and empty it for the next block. Channels the device lacks are dropped.
    pub fn drain_into(&self, data: &mut [f32], channels: usize, frames: usize) {
        let mut used = self.0.used.swap(0, Ordering::Relaxed);
        while used != 0 {
            let channel = used.trailing_zeros() as usize;
            used &= used - 1;
            if channel >= channels {
                continue;
            }
            let cells = &self.0.samples[channel * MAX_SEND_BLOCK..];
            let frames = frames.min(MAX_SEND_BLOCK);
            for (frame, cell) in data.chunks_exact_mut(channels).zip(cells).take(frames) {
                frame[channel] += f32::from_bits(cell.load(Ordering::Relaxed));
            }
        }
    }
}
