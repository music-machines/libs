//! Rendering a graph without a device.

use mm_core::AudioClip;
use mm_graph::{Compiled, GraphError};

/// Render `frames` frames starting at timeline position `start`, in blocks of
/// at most `block` frames, as a device callback would.
pub fn render(
    graph: &mut Compiled,
    sample_rate: u32,
    start: u64,
    frames: usize,
    block: usize,
) -> Result<AudioClip, GraphError> {
    let block = block.clamp(1, graph.max_block());
    let mut clip = AudioClip {
        sample_rate,
        l: Vec::with_capacity(frames),
        r: Vec::with_capacity(frames),
    };
    let mut done = 0usize;
    while done < frames {
        let n = block.min(frames - done);
        let buf = graph.process_at(start + done as u64, n)?;
        clip.l.extend_from_slice(&buf.l[..n]);
        clip.r.extend_from_slice(&buf.r[..n]);
        done += n;
    }
    Ok(clip)
}
