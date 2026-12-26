//! The input as a source in a graph, to be monitored through effects.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use mm_graph::{Buf, Node};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::record::RecordChannels;

/// The most feeds a recorder fills at once.
pub(crate) const MAX_FEEDS: usize = 64;

/// Frames a feed can hold.
const CAPACITY: usize = 1 << 14;

/// One stereo pair of the input, as a graph source; see
/// [`Recorder::monitor_feed`](crate::record::Recorder::monitor_feed). It is
/// silent while monitoring is off and while it has nothing to play, and skips
/// ahead rather than falling behind the input. Dropping it ends the feed.
pub struct MonitorFeed {
    ring: Consumer<f32>,
    /// Frames in the input's latest callback.
    block: Arc<AtomicUsize>,
}

/// The input callback's end of a [`MonitorFeed`].
pub(crate) struct Feed {
    ring: Producer<f32>,
    left: usize,
    right: usize,
    /// Written whether or not the input is being monitored.
    always: bool,
}

pub(crate) fn feed(channels: RecordChannels, block: Arc<AtomicUsize>) -> (Feed, MonitorFeed) {
    let (tx, rx) = RingBuffer::new(CAPACITY * 2);
    let (left, right) = channels.pair();
    let feed = Feed {
        ring: tx,
        left: left as usize,
        right: right as usize,
        always: false,
    };
    (feed, MonitorFeed { ring: rx, block })
}

/// The feeds as the input callback holds them. Ended ones are handed back, so
/// that nothing is freed there.
pub(crate) struct Feeds {
    held: [Option<Feed>; MAX_FEEDS],
    new: Consumer<Feed>,
    ended: Producer<Feed>,
}

impl Feeds {
    pub(crate) fn new(new: Consumer<Feed>, ended: Producer<Feed>) -> Self {
        Self {
            held: std::array::from_fn(|_| None),
            new,
            ended,
        }
    }

    /// Hand back the ended feeds and take on new ones. Real-time safe.
    pub(crate) fn update(&mut self) {
        for slot in &mut self.held {
            let ended = slot.as_ref().is_some_and(|f| f.ring.is_abandoned());
            if ended && !self.ended.is_full() {
                if let Some(feed) = slot.take() {
                    let _ = self.ended.push(feed);
                }
            }
            if slot.is_none() {
                *slot = self.new.pop().ok();
            }
        }
    }

    /// Give every feed its channels of `input`; with monitoring off, only the
    /// feeds of returns. A feed nothing is reading loses the buffer once it is
    /// full. Real-time safe.
    pub(crate) fn write(&mut self, input: &[f32], channels: usize, monitoring: bool) {
        let frames = input.len() / channels;
        for feed in self.held.iter_mut().flatten() {
            if !(monitoring || feed.always) {
                continue;
            }
            let (l, r) = (feed.left, feed.right);
            if let Ok(chunk) = feed.ring.write_chunk_uninit(frames * 2) {
                chunk.fill_from_iter(
                    (0..frames * 2)
                        .map(|i| input[i / 2 * channels + if i % 2 == 0 { l } else { r }]),
                );
            }
        }
    }
}

impl Node for MonitorFeed {
    fn process(&mut self, _input: &Buf, output: &mut Buf, frames: usize) {
        let block = self.block.load(Ordering::Relaxed);
        let have = self.ring.slots() / 2;
        // Input and output run on callbacks of their own, so up to one of each
        // may be waiting; past that it is only delay.
        if have > 2 * block + frames {
            for _ in 0..(have - block - frames) * 2 {
                let _ = self.ring.pop();
            }
        }
        for i in 0..frames {
            // Frames are written whole, so a left sample has its right.
            let (l, r) = match self.ring.slots() {
                0 | 1 => (0.0, 0.0),
                _ => (
                    self.ring.pop().unwrap_or(0.0),
                    self.ring.pop().unwrap_or(0.0),
                ),
            };
            output.l[i] = l;
            output.r[i] = r;
        }
    }
}

/// One stereo pair of the input coming back from outboard gear; see
/// [`Recorder::return_feed`](crate::record::Recorder::return_feed). Unlike a
/// [`MonitorFeed`] it plays whether monitoring is on or not, and it holds the
/// same amount waiting every time, so the delay through it can be measured once
/// and relied on. Dropping it ends the feed.
pub struct ReturnFeed {
    inner: MonitorFeed,
    primed: bool,
    /// The longest read so far. What is held waiting goes by it, so that a
    /// reader that splits its blocks sees the same delay as one that does not.
    span: usize,
}

pub(crate) fn return_feed(channels: RecordChannels, block: Arc<AtomicUsize>) -> (Feed, ReturnFeed) {
    let (mut feed, inner) = feed(channels, block);
    feed.always = true;
    (
        feed,
        ReturnFeed {
            inner,
            primed: false,
            span: 0,
        },
    )
}

impl ReturnFeed {
    /// Fill `left` and `right`, which are as long as each other: silence until
    /// an input callback and a block are waiting. Real-time safe.
    pub fn read(&mut self, left: &mut [f32], right: &mut [f32]) {
        let frames = left.len().min(right.len());
        self.span = self.span.max(frames);
        let hold = self.inner.block.load(Ordering::Relaxed) + self.span;
        let ring = &mut self.inner.ring;
        let mut have = ring.slots() / 2;
        // Nothing was reading for a while: what piled up is from then.
        if have > 2 * hold {
            for _ in 0..(have - hold) * 2 {
                let _ = ring.pop();
            }
            have = hold;
        }
        self.primed = (self.primed && have >= frames) || have >= hold;
        for (l, r) in left.iter_mut().zip(right) {
            (*l, *r) = if self.primed {
                (ring.pop().unwrap_or(0.0), ring.pop().unwrap_or(0.0))
            } else {
                (0.0, 0.0)
            };
        }
    }
}
