//! Audio that arrives and leaves a block at a time, so that neither end of a
//! change of speed or pace has to be whole in memory.

/// Fills each channel's buffer (all of one length) with the input's frames from
/// `start` on. It is never asked for frames past the end.
pub type Read<'a> = dyn FnMut(usize, &mut [Vec<f32>]) + 'a;

/// Takes the next frames of the output, one slice to a channel. Returning false
/// stops the work, which then fails with [`Cancelled`](crate::Cancelled).
pub type Write<'a> = dyn FnMut(&[&[f32]]) -> bool + 'a;

/// Frames read, and handed on, at a time.
pub(crate) const BLOCK: usize = 1 << 16;
/// Input kept behind what was last asked for, for steps back.
const BEHIND: usize = 1 << 15;

/// The stretch of the input held in memory, which moves along it.
pub(crate) struct Sliding<'a, 'b> {
    read: &'a mut Read<'b>,
    frames: usize,
    /// The input frame the buffers start at.
    pub(crate) start: usize,
    pub(crate) held: Vec<Vec<f32>>,
}

impl<'a, 'b> Sliding<'a, 'b> {
    pub(crate) fn new(read: &'a mut Read<'b>, frames: usize, channels: usize) -> Self {
        Self {
            read,
            frames,
            start: 0,
            held: vec![Vec::new(); channels],
        }
    }

    /// Hold the input's frames `from..to`, as far as there is input there.
    pub(crate) fn need(&mut self, from: usize, to: usize) {
        let (from, to) = (from.min(self.frames), to.min(self.frames));
        let end = self.start + self.held.first().map_or(0, Vec::len);
        if from < self.start || from > end {
            self.held.iter_mut().for_each(Vec::clear);
            self.start = from;
        } else if from - self.start > BEHIND + BLOCK {
            let drop = from - self.start - BEHIND;
            for channel in &mut self.held {
                channel.drain(..drop);
            }
            self.start += drop;
        }
        let end = self.start + self.held.first().map_or(0, Vec::len);
        if to > end {
            let n = (to - end).max(BLOCK).min(self.frames - end);
            let mut more = vec![vec![0.0; n]; self.held.len()];
            (self.read)(end, &mut more);
            for (channel, more) in self.held.iter_mut().zip(more) {
                channel.extend(more);
            }
        }
    }
}

/// Run `work`, which streams from slices, and collect what it writes.
pub(crate) fn collect<E>(
    channels: &[&[f32]],
    len: usize,
    work: impl FnOnce(&mut Read, &mut Write) -> Result<(), E>,
) -> Result<Vec<Vec<f32>>, E> {
    let mut read = |start: usize, out: &mut [Vec<f32>]| {
        for (out, input) in out.iter_mut().zip(channels) {
            let n = out.len();
            out.copy_from_slice(&input[start..start + n]);
        }
    };
    let mut collected: Vec<Vec<f32>> = channels.iter().map(|_| Vec::with_capacity(len)).collect();
    let mut write = |block: &[&[f32]]| {
        for (all, block) in collected.iter_mut().zip(block) {
            all.extend_from_slice(block);
        }
        true
    };
    work(&mut read, &mut write)?;
    Ok(collected)
}
