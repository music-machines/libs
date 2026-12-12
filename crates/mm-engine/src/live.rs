//! Live graph playback: a transport, and a wait-free way to replace the graph.
//!
//! Handoff protocol (the audio thread never allocates, frees, locks, or waits):
//!
//! ```text
//! control thread                          audio thread
//! --------------                          ------------
//! publish(g): box it, swap into mailbox   each callback: if the retire queue has
//!   (frees any graph that was never          room, swap mailbox -> null; install the
//!   installed)                               new graph; push the OLD graph to the
//! collect(): pop retired graphs and        retire queue instead of dropping it
//!   drop them here
//! ```

use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use mm_graph::Compiled;
use rtrb::{Consumer, Producer, RingBuffer};

use crate::Stats;

/// Play/pause state and the playhead, shared between threads.
pub struct Transport {
    playing: AtomicBool,
    position: AtomicU64,
    // Loop range, guarded by a sequence counter (odd while being written) so
    // the audio thread never sees a start from one range and an end from another.
    loop_seq: AtomicU64,
    loop_enabled: AtomicBool,
    loop_start: AtomicU64,
    loop_end: AtomicU64,
    // Count-in: clicks played before the playhead starts to move.
    count_in_left: AtomicU64,
    count_in_total: AtomicU64,
    count_in_beat: AtomicU64,
    count_in_bar: AtomicU64,
}

/// A loop range in sample frames: `start` is included, `end` is not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoopRange {
    pub start: u64,
    pub end: u64,
}

impl Transport {
    pub fn new() -> Self {
        Self {
            playing: AtomicBool::new(false),
            position: AtomicU64::new(0),
            loop_seq: AtomicU64::new(0),
            loop_enabled: AtomicBool::new(false),
            loop_start: AtomicU64::new(0),
            loop_end: AtomicU64::new(0),
            count_in_left: AtomicU64::new(0),
            count_in_total: AtomicU64::new(0),
            count_in_beat: AtomicU64::new(0),
            count_in_bar: AtomicU64::new(1),
        }
    }

    /// Loop `start..end` (frames) while playing. When the playhead reaches
    /// `end` it continues at `start` with no gap, even in the middle of an
    /// audio block. Returns false and changes nothing if the range is empty.
    /// A playhead already past `end` plays on without looping.
    pub fn set_loop(&self, start: u64, end: u64) -> bool {
        if end <= start {
            return false;
        }
        self.loop_seq.fetch_add(1, Ordering::AcqRel);
        self.loop_start.store(start, Ordering::Relaxed);
        self.loop_end.store(end, Ordering::Relaxed);
        self.loop_enabled.store(true, Ordering::Relaxed);
        self.loop_seq.fetch_add(1, Ordering::Release);
        true
    }

    pub fn clear_loop(&self) {
        self.loop_seq.fetch_add(1, Ordering::AcqRel);
        self.loop_enabled.store(false, Ordering::Relaxed);
        self.loop_seq.fetch_add(1, Ordering::Release);
    }

    /// The current loop range, if one is set.
    pub fn loop_range(&self) -> Option<LoopRange> {
        // Wait-free: if a writer is mid-update, report no loop for this call.
        let before = self.loop_seq.load(Ordering::Acquire);
        if before & 1 == 1 || !self.loop_enabled.load(Ordering::Relaxed) {
            return None;
        }
        let range = LoopRange {
            start: self.loop_start.load(Ordering::Relaxed),
            end: self.loop_end.load(Ordering::Relaxed),
        };
        std::sync::atomic::fence(Ordering::Acquire);
        (self.loop_seq.load(Ordering::Relaxed) == before).then_some(range)
    }
    /// Click for `beats` beats before the playhead starts moving, the next
    /// time (or while) the transport plays. Each beat lasts `frames_per_beat`
    /// frames and every `beats_per_bar`th is accented. A recorder attached to
    /// this transport waits until the count-in is over. Zero beats cancels.
    pub fn count_in(&self, beats: u32, frames_per_beat: f64, beats_per_bar: u32) {
        let total = (beats as f64 * frames_per_beat.max(0.0)).round() as u64;
        self.count_in_left.store(0, Ordering::Release);
        self.count_in_total.store(total, Ordering::Relaxed);
        self.count_in_beat
            .store(frames_per_beat.to_bits(), Ordering::Relaxed);
        self.count_in_bar
            .store(beats_per_bar.max(1) as u64, Ordering::Relaxed);
        self.count_in_left.store(total, Ordering::Release);
    }

    /// Frames of count-in still to play.
    pub fn count_in_remaining(&self) -> u64 {
        self.count_in_left.load(Ordering::Acquire)
    }

    pub fn play(&self) {
        self.playing.store(true, Ordering::Release);
    }
    pub fn pause(&self) {
        self.playing.store(false, Ordering::Release);
    }
    pub fn is_playing(&self) -> bool {
        self.playing.load(Ordering::Acquire)
    }
    /// Playhead in sample frames since the start.
    pub fn position(&self) -> u64 {
        self.position.load(Ordering::Acquire)
    }
    pub fn seek(&self, frame: u64) {
        self.position.store(frame, Ordering::Release);
    }
}

impl Default for Transport {
    fn default() -> Self {
        Self::new()
    }
}

/// Fill `out` with the part of the count-in that has `left` frames to go.
fn count_in_click(t: &Transport, out: &mut [f32], channels: usize, left: u64, sample_rate: u32) {
    let total = t.count_in_total.load(Ordering::Relaxed);
    let beat = f64::from_bits(t.count_in_beat.load(Ordering::Relaxed)).max(1.0);
    let bar = t.count_in_bar.load(Ordering::Relaxed).max(1);
    let elapsed = total.saturating_sub(left);
    for (i, frame) in out.chunks_mut(channels).enumerate() {
        let n = (elapsed + i as u64) as f64 + 1e-9;
        let index = (n / beat).floor();
        let s = mm_dsp::click_sample(
            n - index * beat,
            (index as u64).is_multiple_of(bar),
            sample_rate as f32,
        );
        frame.fill(0.0);
        frame.iter_mut().take(2).for_each(|x| *x = s);
    }
}

/// Holds at most one pending graph. Frees it if it is never installed.
struct Mailbox(AtomicPtr<Compiled>);

impl Drop for Mailbox {
    fn drop(&mut self) {
        let p = *self.0.get_mut();
        if !p.is_null() {
            // SAFETY: non-null pointers in the mailbox always come from Box::into_raw
            // in `publish`, and we have exclusive access (last Arc dropped).
            drop(unsafe { Box::from_raw(p) });
        }
    }
}

/// Control-thread end: publish new graphs, reclaim old ones.
pub struct GraphHandle {
    mailbox: Arc<Mailbox>,
    retired: Consumer<Box<Compiled>>,
}

impl GraphHandle {
    /// Hand a new graph to the audio thread. If an earlier one was never picked
    /// up, it is replaced and freed here. Frees retired graphs too.
    pub fn publish(&mut self, graph: Compiled) {
        self.collect();
        self.publish_without_collect(graph);
    }

    /// Like `publish`, but leaves retired graphs queued. Exists so tests can
    /// exercise the audio thread's full-retire-queue path.
    #[doc(hidden)]
    pub fn publish_without_collect(&mut self, graph: Compiled) {
        let p = Box::into_raw(Box::new(graph));
        let old = self.mailbox.0.swap(p, Ordering::AcqRel);
        if !old.is_null() {
            // SAFETY: came from Box::into_raw in a previous `publish` and the audio
            // thread has not taken it (the swap above gave it back to us).
            drop(unsafe { Box::from_raw(old) });
        }
    }

    /// Drop graphs the audio thread has finished with. Returns how many.
    pub fn collect(&mut self) -> usize {
        let mut n = 0;
        while let Ok(g) = self.retired.pop() {
            drop(g);
            n += 1;
        }
        n
    }
}

/// Audio-thread end. Call `process` from the device callback.
pub struct GraphPlayer {
    mailbox: Arc<Mailbox>,
    retire: Producer<Box<Compiled>>,
    current: Option<Box<Compiled>>,
    transport: Arc<Transport>,
    stats: Arc<Stats>,
    sample_rate: u32,
    channels: usize,
}

/// Create the three linked pieces. The transport starts paused.
pub fn channel(
    sample_rate: u32,
    channels: u16,
    stats: Arc<Stats>,
) -> (GraphPlayer, GraphHandle, Arc<Transport>) {
    let mailbox = Arc::new(Mailbox(AtomicPtr::new(std::ptr::null_mut())));
    let (retire, retired) = RingBuffer::new(8);
    let transport = Arc::new(Transport::new());
    (
        GraphPlayer {
            mailbox: mailbox.clone(),
            retire,
            current: None,
            transport: transport.clone(),
            stats,
            sample_rate,
            channels: channels as usize,
        },
        GraphHandle { mailbox, retired },
        transport,
    )
}

impl GraphPlayer {
    /// Fill one interleaved output buffer. Must not allocate, lock, or block.
    pub fn process(&mut self, data: &mut [f32]) {
        let t0 = Instant::now();
        let frames = data.len() / self.channels;

        // Only take a new graph if there is room to retire the old one, so we
        // never have to drop (free) anything here.
        if self.retire.slots() > 0 {
            let p = self.mailbox.0.swap(std::ptr::null_mut(), Ordering::AcqRel);
            if !p.is_null() {
                // SAFETY: produced by Box::into_raw in `publish`; the swap gave us
                // exclusive ownership.
                let new = unsafe { Box::from_raw(p) };
                if let Some(old) = self.current.replace(new) {
                    // Cannot fail: we checked for a free slot and are the only producer.
                    let _ = self.retire.push(old);
                }
            }
        }

        match (&mut self.current, self.transport.is_playing()) {
            (Some(graph), true) => {
                let ch = self.channels;
                let loop_range = self.transport.loop_range();
                let first = self.transport.position();
                let mut pos = first;
                let mut done = 0;
                let left = self.transport.count_in_remaining();
                if left > 0 {
                    done = (left.min(frames as u64)) as usize;
                    count_in_click(
                        &self.transport,
                        &mut data[..done * ch],
                        ch,
                        left,
                        self.sample_rate,
                    );
                    // A cancel made during this callback wins over the countdown.
                    let _ = self.transport.count_in_left.compare_exchange(
                        left,
                        left - done as u64,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    );
                }
                while done < frames {
                    let mut n = (frames - done).min(graph.max_block());
                    // Stop each render at the loop end so the wrap lands on the exact frame.
                    let wrap = loop_range.filter(|r| pos < r.end);
                    if let Some(r) = wrap {
                        n = n.min((r.end - pos) as usize);
                    }
                    let Ok(buf) = graph.process_at(pos, n) else {
                        data[done * ch..].fill(0.0);
                        pos += (frames - done) as u64;
                        break;
                    };
                    for i in 0..n {
                        let frame = &mut data[(done + i) * ch..(done + i + 1) * ch];
                        if ch == 1 {
                            frame[0] = (buf.l[i] + buf.r[i]) * 0.5;
                        } else {
                            frame[0] = buf.l[i];
                            frame[1] = buf.r[i];
                            frame[2..].fill(0.0);
                        }
                    }
                    done += n;
                    pos += n as u64;
                    if let Some(r) = wrap {
                        if pos == r.end {
                            pos = r.start;
                        }
                    }
                }
                // A seek made during this callback wins over our advance.
                let _ = self.transport.position.compare_exchange(
                    first,
                    pos,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
            _ => data.fill(0.0),
        }

        let period_ns = frames as u64 * 1_000_000_000 / self.sample_rate as u64;
        self.stats
            .record(frames as u64, t0.elapsed().as_nanos() as u64, period_ns);
    }
}
