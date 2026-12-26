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

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicPtr, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use crate::hardware::{HardwareOuts, MAX_SEND_BLOCK};
use mm_graph::Compiled;
use rtrb::{Consumer, Producer, RingBuffer};

use crate::tape::{Tape, MAX_SHUTTLE, MAX_SPEED, MAX_TRIM, MIN_SPEED};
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
    // Where the audio thread was at a known time, for [`Transport::position_at`].
    // Guarded by a sequence counter like the loop range; only the audio thread
    // writes it.
    epoch: Instant,
    clock_seq: AtomicU64,
    clock_nanos: AtomicU64,
    clock_frame: AtomicI64,
    clock_block: AtomicU64,
    clock_loops: AtomicU64,
    // Times the playhead has gone round the loop; only the audio thread writes it.
    loops: AtomicU64,
    runs: AtomicU64,
    // For [`Transport::heard_position`]: the graph's latency, where the current
    // run of playback started, and whether it has looped since.
    latency: AtomicU64,
    run_start: AtomicU64,
    looped: AtomicBool,
    // How fast the timeline plays, and the two ways of hearing it while the
    // playhead is wound or dragged. Speeds are f64 bits.
    speed: AtomicU64,
    follow: AtomicU64,
    shuttle: AtomicU64,
    scrub: AtomicU64,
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
            epoch: Instant::now(),
            clock_seq: AtomicU64::new(0),
            clock_nanos: AtomicU64::new(0),
            clock_frame: AtomicI64::new(0),
            clock_block: AtomicU64::new(0),
            clock_loops: AtomicU64::new(0),
            loops: AtomicU64::new(0),
            runs: AtomicU64::new(0),
            latency: AtomicU64::new(0),
            run_start: AtomicU64::new(0),
            looped: AtomicBool::new(false),
            speed: AtomicU64::new(1.0f64.to_bits()),
            follow: AtomicU64::new(0),
            shuttle: AtomicU64::new(0.0f64.to_bits()),
            scrub: AtomicU64::new(u64::MAX),
        }
    }

    /// Frames the playing graph's output lags [`Transport::position`], from its
    /// delay compensation. The device's own latency is not part of it.
    pub fn latency(&self) -> u64 {
        self.latency.load(Ordering::Relaxed)
    }

    /// The timeline frame now coming out of the graph: [`Transport::position`]
    /// less the graph's [`latency`](Self::latency), going back round the loop if
    /// it has just wrapped, and never before where playback started. While
    /// paused it is the position itself.
    pub fn heard_position(&self) -> u64 {
        let position = self.position();
        let latency = self.latency();
        if latency == 0 || !self.is_playing() {
            return position;
        }
        if self.looped.load(Ordering::Relaxed) {
            match self.loop_range() {
                Some(r) if position >= r.start && position - r.start < latency => {
                    return r.end.saturating_sub(latency - (position - r.start));
                }
                _ => return position.saturating_sub(latency),
            }
        }
        position
            .saturating_sub(latency)
            .max(self.run_start.load(Ordering::Relaxed))
    }

    /// The frame that was being heard at `at`, while playing: what a player
    /// pressing a key then was playing along to. It is worked out from the last
    /// audio callback, taking the graph's [`latency`](Self::latency) and one
    /// buffer of output latency into account (the
    /// device's own latency is not known and not included). It is negative
    /// during a count-in that started at frame 0. `None` when paused, or
    /// before the first callback after playing started.
    pub fn position_at(&self, at: Instant, sample_rate: u32) -> Option<i64> {
        self.position_and_loops_at(at, sample_rate).map(|p| p.0)
    }

    /// [`Transport::position_at`], with how many times the playhead had gone
    /// round a loop by then. The count only rises, so the difference of two
    /// says how many times round lie between them. A frame just before the
    /// loop's start, with a count that has just risen, is from the end of the
    /// time round before.
    pub fn position_and_loops_at(&self, at: Instant, sample_rate: u32) -> Option<(i64, u64)> {
        if !self.is_playing() {
            return None;
        }
        // Retry a few times if the audio thread is writing; never spin for long.
        for _ in 0..8 {
            let before = self.clock_seq.load(Ordering::Acquire);
            let nanos = self.clock_nanos.load(Ordering::Relaxed);
            let frame = self.clock_frame.load(Ordering::Relaxed);
            let block = self.clock_block.load(Ordering::Relaxed);
            let loops = self.clock_loops.load(Ordering::Relaxed);
            std::sync::atomic::fence(Ordering::Acquire);
            if before & 1 == 1 || self.clock_seq.load(Ordering::Relaxed) != before {
                std::hint::spin_loop();
                continue;
            }
            if block == 0 {
                return None;
            }
            let at = at.saturating_duration_since(self.epoch).as_nanos() as i128;
            let elapsed = (at - nanos as i128) * sample_rate as i128 / 1_000_000_000;
            let graph = i128::from(self.latency());
            let frame = (frame as i128 + elapsed - block as i128 - graph) as i64;
            return Some((frame, loops));
        }
        None
    }

    /// Audio thread only: at `now` the callback started rendering `frames`
    /// frames of timeline beginning at `frame`. Zero frames means stopped.
    fn set_clock(&self, now: Instant, frame: i64, frames: u64) {
        let nanos = now.saturating_duration_since(self.epoch).as_nanos() as u64;
        self.clock_seq.fetch_add(1, Ordering::AcqRel);
        self.clock_nanos.store(nanos, Ordering::Relaxed);
        self.clock_frame.store(frame, Ordering::Relaxed);
        self.clock_block.store(frames, Ordering::Relaxed);
        self.clock_loops
            .store(self.loops.load(Ordering::Relaxed), Ordering::Relaxed);
        self.clock_seq.fetch_add(1, Ordering::Release);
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

    /// How many times the playhead has gone round a loop so far; it only rises.
    pub fn loops(&self) -> u64 {
        self.loops.load(Ordering::Relaxed)
    }

    /// How many runs of playback have begun: one each time it starts, and one
    /// for each seek while playing. Going round a loop is the same run.
    pub fn runs(&self) -> u64 {
        self.runs.load(Ordering::Relaxed)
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

    /// Play the timeline this many times as fast, pitch and all, within
    /// [`MIN_SPEED`] to [`MAX_SPEED`]. 1 plays it untouched. While another
    /// speed is in force [`position_at`](Self::position_at) is only
    /// approximate, so don't record then.
    pub fn set_speed(&self, speed: f64) {
        let speed = if speed.is_finite() { speed } else { 1.0 };
        self.speed.store(
            speed.clamp(MIN_SPEED, MAX_SPEED).to_bits(),
            Ordering::Release,
        );
    }
    pub fn speed(&self) -> f64 {
        f64::from_bits(self.speed.load(Ordering::Acquire))
    }

    /// Follow another machine's time: play at `rate` times the speed, a trim
    /// that may be changed every callback without a break in the sound. While
    /// one is set the sound is resampled, even at 1; `None` stops following.
    pub fn set_follow(&self, rate: Option<f64>) {
        let bits = rate
            .filter(|r| r.is_finite())
            .map_or(0, |r| r.clamp(1.0 - MAX_TRIM, 1.0 + MAX_TRIM).to_bits());
        self.follow.store(bits, Ordering::Release);
    }

    /// The trim set by [`set_follow`](Self::set_follow).
    pub fn follow(&self) -> Option<f64> {
        Some(self.follow.load(Ordering::Acquire))
            .filter(|&bits| bits != 0)
            .map(f64::from_bits)
    }

    /// Wind the playhead at this many times playing speed, backwards if
    /// negative, sounding snippets of what passes, playing or not. 0 stops.
    pub fn set_shuttle(&self, rate: f64) {
        let rate = if rate.is_finite() { rate } else { 0.0 };
        self.shuttle.store(
            rate.clamp(-MAX_SHUTTLE, MAX_SHUTTLE).to_bits(),
            Ordering::Release,
        );
    }
    pub fn shuttle(&self) -> f64 {
        f64::from_bits(self.shuttle.load(Ordering::Acquire))
    }

    /// Drag the playhead towards `frame`, sounding what it passes; it is silent
    /// once there. `None` lets go.
    pub fn set_scrub(&self, frame: Option<u64>) {
        self.scrub.store(
            frame.map_or(u64::MAX, |f| f.min(u64::MAX - 1)),
            Ordering::Release,
        );
    }
    pub fn scrub(&self) -> Option<u64> {
        Some(self.scrub.load(Ordering::Acquire)).filter(|&f| f != u64::MAX)
    }

    /// Audio thread: move the playhead from `from`, unless a seek got there
    /// first.
    pub(crate) fn advance(&self, from: u64, to: u64) {
        let _ = self
            .position
            .compare_exchange(from, to, Ordering::AcqRel, Ordering::Acquire);
    }

    /// Audio thread: the playhead went round the loop.
    pub(crate) fn note_loop(&self) {
        self.looped.store(true, Ordering::Relaxed);
        self.loops.fetch_add(1, Ordering::Relaxed);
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

impl Mailbox {
    fn new() -> Self {
        Self(AtomicPtr::new(std::ptr::null_mut()))
    }

    /// Control thread: leave `graph` for the audio thread, freeing one that was
    /// left earlier and never picked up.
    fn post(&self, graph: Compiled) {
        let p = Box::into_raw(Box::new(graph));
        let old = self.0.swap(p, Ordering::AcqRel);
        if !old.is_null() {
            // SAFETY: came from Box::into_raw in a previous `post` and the audio
            // thread has not taken it (the swap above gave it back to us).
            drop(unsafe { Box::from_raw(old) });
        }
    }

    /// Audio thread: install a waiting graph into `current`, retiring the one
    /// it replaces. Only takes it if there is room to retire the old one, so
    /// nothing is ever dropped (freed) here.
    fn receive(&self, current: &mut Option<Box<Compiled>>, retire: &mut Producer<Box<Compiled>>) {
        if retire.slots() == 0 {
            return;
        }
        let p = self.0.swap(std::ptr::null_mut(), Ordering::AcqRel);
        if !p.is_null() {
            // SAFETY: produced by Box::into_raw in `post`; the swap gave us
            // exclusive ownership.
            let new = unsafe { Box::from_raw(p) };
            if let Some(old) = current.replace(new) {
                // Cannot fail: we checked for a free slot and are the only producer.
                let _ = retire.push(old);
            }
        }
    }
}

/// Control-thread end: publish new graphs, reclaim old ones.
pub struct GraphHandle {
    mailbox: Arc<Mailbox>,
    monitor_mailbox: Arc<Mailbox>,
    retired: Consumer<Box<Compiled>>,
    hardware: HardwareOuts,
}

impl GraphHandle {
    /// Where nodes of the graphs given to this player send to other device
    /// channels than the first two.
    pub fn hardware(&self) -> HardwareOuts {
        self.hardware.clone()
    }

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
        self.mailbox.post(graph);
    }

    /// Hand the audio thread a second graph, for playing instruments live. It
    /// runs in every callback, whether or not the transport is playing, and is
    /// added to the output. Its position counts up without stopping and has
    /// nothing to do with the playhead, so it should hold no timeline nodes.
    /// Publish a silent graph to stop.
    pub fn publish_monitor(&mut self, graph: Compiled) {
        self.collect();
        self.monitor_mailbox.post(graph);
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
    monitor_mailbox: Arc<Mailbox>,
    monitor: Option<Box<Compiled>>,
    monitor_position: u64,
    hardware: HardwareOuts,
    /// Where the next block of the timeline starts if nothing moves it.
    next_position: Option<u64>,
    tape: Tape,
    jogging: bool,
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
    let mailbox = Arc::new(Mailbox::new());
    let monitor_mailbox = Arc::new(Mailbox::new());
    let hardware = HardwareOuts::new();
    let (retire, retired) = RingBuffer::new(8);
    let transport = Arc::new(Transport::new());
    (
        GraphPlayer {
            mailbox: mailbox.clone(),
            retire,
            current: None,
            monitor_mailbox: monitor_mailbox.clone(),
            hardware: hardware.clone(),
            monitor: None,
            monitor_position: 0,
            next_position: None,
            tape: Tape::new(sample_rate),
            jogging: false,
            transport: transport.clone(),
            stats,
            sample_rate,
            channels: channels as usize,
        },
        GraphHandle {
            mailbox,
            monitor_mailbox,
            hardware,
            retired,
        },
        transport,
    )
}

impl GraphPlayer {
    /// Fill one interleaved output buffer. Must not allocate, lock, or block.
    pub fn process(&mut self, data: &mut [f32]) {
        let t0 = Instant::now();
        let frames = data.len() / self.channels;

        self.mailbox.receive(&mut self.current, &mut self.retire);
        self.monitor_mailbox
            .receive(&mut self.monitor, &mut self.retire);

        let jog = self.transport.scrub().is_some() || self.transport.shuttle() != 0.0;
        let started = !std::mem::replace(&mut self.jogging, jog && self.current.is_some());
        match (&mut self.current, self.transport.is_playing()) {
            (Some(graph), _) if jog => {
                self.next_position = None;
                self.tape.stop();
                self.transport.set_clock(t0, 0, 0);
                let ch = self.channels;
                self.tape.jog(graph, &self.transport, data, ch, started);
                self.hardware.clear();
            }
            (Some(graph), true) => {
                let ch = self.channels;
                let loop_range = self.transport.loop_range();
                let first = self.transport.position();
                let mut pos = first;
                let mut done = 0;
                // Started, or moved: what the delay lines hold is from elsewhere.
                if self.next_position != Some(first) {
                    graph.flush_delays();
                    self.transport.run_start.store(first, Ordering::Relaxed);
                    self.transport.looped.store(false, Ordering::Relaxed);
                    self.transport.runs.fetch_add(1, Ordering::Relaxed);
                }
                let left = self.transport.count_in_remaining();
                self.transport
                    .set_clock(t0, first as i64 - left as i64, frames as u64);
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
                let follow = self.transport.follow();
                let speed = self.transport.speed() * follow.unwrap_or(1.0);
                if speed == 1.0 && follow.is_none() {
                    self.tape.stop();
                } else if done < frames {
                    pos = self.tape.play(
                        graph,
                        &self.transport,
                        &mut data[done * ch..],
                        ch,
                        pos,
                        speed,
                        loop_range,
                        self.next_position != Some(first),
                    );
                    // The tape renders ahead and resamples: what was sent to
                    // the hardware meanwhile is not in step, so is left out.
                    self.hardware.clear();
                    done = frames;
                }
                while done < frames {
                    let mut n = (frames - done).min(graph.max_block()).min(MAX_SEND_BLOCK);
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
                    self.hardware.drain_into(&mut data[done * ch..], ch, n);
                    done += n;
                    pos += n as u64;
                    if let Some(r) = wrap {
                        if pos == r.end {
                            pos = r.start;
                            self.transport.looped.store(true, Ordering::Relaxed);
                            self.transport.loops.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
                self.next_position = Some(pos);
                self.transport
                    .latency
                    .store(graph.latency() as u64, Ordering::Relaxed);
                // A seek made during this callback wins over our advance.
                let _ = self.transport.position.compare_exchange(
                    first,
                    pos,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
            _ => {
                self.tape.stop();
                self.next_position = None;
                self.transport.set_clock(t0, 0, 0);
                data.fill(0.0);
            }
        }
        self.add_monitor(data, frames);

        let period_ns = frames as u64 * 1_000_000_000 / self.sample_rate as u64;
        self.stats
            .record(frames as u64, t0.elapsed().as_nanos() as u64, period_ns);
    }

    /// Mix the monitor graph into the buffer.
    fn add_monitor(&mut self, data: &mut [f32], frames: usize) {
        let Some(graph) = &mut self.monitor else {
            return;
        };
        let ch = self.channels;
        let mut done = 0;
        while done < frames {
            let n = (frames - done).min(graph.max_block()).min(MAX_SEND_BLOCK);
            let Ok(buf) = graph.process_at(self.monitor_position, n) else {
                return;
            };
            for i in 0..n {
                let frame = &mut data[(done + i) * ch..(done + i + 1) * ch];
                if ch == 1 {
                    frame[0] += (buf.l[i] + buf.r[i]) * 0.5;
                } else {
                    frame[0] += buf.l[i];
                    frame[1] += buf.r[i];
                }
            }
            self.hardware.drain_into(&mut data[done * ch..], ch, n);
            done += n;
            self.monitor_position += n as u64;
        }
    }
}
