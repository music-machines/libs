//! Playing the timeline as a tape machine would: faster or slower with the
//! pitch following ([`Transport::set_speed`]), and the short snippets heard
//! while winding or dragging the playhead ([`Transport::set_shuttle`],
//! [`Transport::set_scrub`]). Everything here runs on the audio thread, in
//! buffers made beforehand.

use mm_graph::Compiled;

use crate::live::{LoopRange, Transport};

/// The slowest and fastest the timeline plays.
pub const MIN_SPEED: f64 = 0.25;
pub const MAX_SPEED: f64 = 4.0;
/// The furthest a following transport is trimmed from its speed.
pub const MAX_TRIM: f64 = 0.05;
/// The fastest the playhead is wound or dragged, either way.
pub const MAX_SHUTTLE: f64 = 8.0;
/// How far a snippet's pitch follows the winding; past this it skips ahead
/// instead.
const MAX_GRAIN_SPEED: f64 = 2.0;
/// A drag slower than this is standing still, and silent.
const STILL: f64 = 0.02;

/// Output frames handled at a time.
const CHUNK: usize = 256;
/// The rendered frames held while resampling: more than a chunk needs at
/// [`MAX_SPEED`].
const RING: usize = 4096;

/// A snippet of the timeline: `len` frames from `start`, played forwards or,
/// with a negative `speed`, backwards.
#[derive(Default)]
struct Grain {
    start: u64,
    len: usize,
    speed: f64,
    /// Where the playhead was, to report while this one is heard.
    at: f64,
    rendered: usize,
    audio: Vec<[f32; 2]>,
}

pub(crate) struct Tape {
    ring: Vec<[f32; 2]>,
    /// Frames written to the ring since it was last emptied.
    rendered: u64,
    /// Where in those frames the next output frame reads.
    read: f64,
    /// The timeline frame the next one rendered comes from.
    cursor: u64,
    /// The timeline position heard next.
    playhead: f64,
    active: bool,

    grain: usize,
    fade: usize,
    front: Grain,
    back: Grain,
    /// Output frames of the front grain already played.
    played: usize,
    /// Where the grain after the back one begins.
    head: f64,
    /// The position last given to the transport while jogging, to tell a seek.
    reported: Option<u64>,
}

fn hermite(y: [f32; 4], t: f32) -> f32 {
    let c1 = 0.5 * (y[2] - y[0]);
    let c2 = y[0] - 2.5 * y[1] + 2.0 * y[2] - 0.5 * y[3];
    let c3 = 0.5 * (y[3] - y[0]) + 1.5 * (y[1] - y[2]);
    ((c3 * t + c2) * t + c1) * t + y[1]
}

fn put(frame: &mut [f32], [l, r]: [f32; 2]) {
    if let [mono] = frame {
        *mono = (l + r) * 0.5;
    } else {
        frame.fill(0.0);
        frame[0] = l;
        frame[1] = r;
    }
}

/// Render `len` frames of the timeline from `position`, a frame at a time into
/// `to` (its index counting from 0).
fn render(
    graph: &mut Compiled,
    mut position: u64,
    len: usize,
    mut to: impl FnMut(usize, [f32; 2]),
) {
    let mut done = 0;
    while done < len {
        let n = (len - done).min(graph.max_block());
        match graph.process_at(position, n) {
            Ok(buf) => (0..n).for_each(|i| to(done + i, [buf.l[i], buf.r[i]])),
            Err(_) => (0..n).for_each(|i| to(done + i, [0.0; 2])),
        }
        done += n;
        position += n as u64;
    }
}

impl Tape {
    pub(crate) fn new(sample_rate: u32) -> Self {
        // Snippets of a twenty-fifth of a second, faded over five thousandths.
        let grain = (sample_rate as usize / 25).max(64);
        let buffer = || Grain {
            audio: vec![[0.0; 2]; grain * MAX_GRAIN_SPEED as usize + 4],
            ..Grain::default()
        };
        Self {
            ring: vec![[0.0; 2]; RING],
            rendered: 0,
            read: 0.0,
            cursor: 0,
            playhead: 0.0,
            active: false,
            grain,
            fade: (sample_rate as usize / 200).max(1),
            front: buffer(),
            back: buffer(),
            played: 0,
            head: 0.0,
            reported: None,
        }
    }

    /// Stop holding on to what was rendered ahead.
    pub(crate) fn stop(&mut self) {
        self.active = false;
    }

    /// Fill `out` with the timeline from `from` at `speed`, and return where
    /// the playhead got to. `jumped` says `from` does not follow on from the
    /// last call.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn play(
        &mut self,
        graph: &mut Compiled,
        transport: &Transport,
        out: &mut [f32],
        channels: usize,
        from: u64,
        speed: f64,
        loop_range: Option<LoopRange>,
        jumped: bool,
    ) -> u64 {
        if jumped || !self.active || self.playhead as u64 != from {
            self.active = true;
            self.rendered = 0;
            self.read = 0.0;
            self.cursor = from;
            self.playhead = from as f64;
        }
        for chunk in out.chunks_mut(CHUNK * channels) {
            let frames = chunk.len() / channels;
            // Up to two frames past the last one read, for the curve.
            let need = (self.read + (frames - 1) as f64 * speed) as u64 + 3;
            while self.rendered < need {
                let mut n = (need - self.rendered).min(graph.max_block() as u64);
                let wrap = loop_range.filter(|r| self.cursor < r.end);
                if let Some(r) = wrap {
                    n = n.min(r.end - self.cursor);
                }
                let (ring, at) = (&mut self.ring, self.rendered);
                render(graph, self.cursor, n as usize, |i, frame| {
                    ring[(at + i as u64) as usize % RING] = frame;
                });
                self.rendered += n;
                self.cursor += n;
                if let Some(r) = wrap.filter(|r| self.cursor == r.end) {
                    self.cursor = r.start;
                }
            }
            for frame in chunk.chunks_mut(channels) {
                let k = self.read as u64;
                let t = (self.read - k as f64) as f32;
                let four =
                    [k.saturating_sub(1), k, k + 1, k + 2].map(|i| self.ring[i as usize % RING]);
                put(frame, [0, 1].map(|c| hermite(four.map(|f| f[c]), t)));
                self.read += speed;
                let before = self.playhead;
                self.playhead += speed;
                if let Some(r) = loop_range {
                    let end = r.end as f64;
                    if before < end && self.playhead >= end {
                        self.playhead -= (r.end - r.start) as f64;
                        transport.note_loop();
                    }
                }
            }
        }
        self.playhead as u64
    }

    /// Decide what the back grain holds, from where the head is.
    fn plan(&mut self, scrub: Option<u64>, shuttle: f64) {
        let grain = self.grain as f64;
        let speed = match scrub {
            Some(to) => ((to as f64 - self.head) / grain).clamp(-MAX_SHUTTLE, MAX_SHUTTLE),
            None => shuttle,
        };
        let back = &mut self.back;
        back.at = self.head;
        back.rendered = 0;
        back.len = 0;
        back.speed = 0.0;
        if speed.abs() < STILL {
            if let Some(to) = scrub {
                self.head = to as f64;
                back.at = self.head;
            }
            return;
        }
        back.speed = speed.clamp(-MAX_GRAIN_SPEED, MAX_GRAIN_SPEED);
        let span = (grain * back.speed.abs()).ceil() as usize + 2;
        let head = self.head as u64;
        if speed > 0.0 {
            back.start = head;
            back.len = span;
        } else {
            back.start = head.saturating_sub(span as u64);
            back.len = (head - back.start) as usize;
        }
        self.head = (self.head + speed * grain).max(0.0);
    }

    /// Render the back grain as far as `len` frames.
    fn prepare(&mut self, graph: &mut Compiled, len: usize) {
        let back = &mut self.back;
        let len = len.min(back.len);
        if back.rendered >= len {
            return;
        }
        if back.rendered == 0 {
            graph.flush_delays();
        }
        let (audio, done) = (&mut back.audio, back.rendered);
        render(graph, back.start + done as u64, len - done, |i, frame| {
            audio[done + i] = frame
        });
        back.rendered = len;
    }

    /// Fill `out` with snippets, following the transport's scrub target or, with
    /// none, its winding speed. `started` says it was not doing so before.
    pub(crate) fn jog(
        &mut self,
        graph: &mut Compiled,
        transport: &Transport,
        out: &mut [f32],
        channels: usize,
        started: bool,
    ) {
        let scrub = transport.scrub();
        let shuttle = transport.shuttle();
        let at = transport.position();
        // Just begun, or somebody moved the playhead.
        if started || self.reported != Some(at) {
            self.head = at as f64;
            self.front.len = 0;
            self.front.at = self.head;
            self.played = 0;
            self.plan(scrub, shuttle);
        }
        for chunk in out.chunks_mut(CHUNK * channels) {
            let frames = chunk.len() / channels;
            // The next grain is rendered a share at a time while this one plays.
            let due = (self.played + frames).min(self.grain);
            self.prepare(graph, self.back.len * due / self.grain);
            for frame in chunk.chunks_mut(channels) {
                if self.played == self.grain {
                    self.prepare(graph, usize::MAX);
                    std::mem::swap(&mut self.front, &mut self.back);
                    self.played = 0;
                    self.plan(scrub, shuttle);
                }
                let front = &self.front;
                let along = self.played as f64 * front.speed.abs();
                let k = along as usize;
                let t = (along - k as f64) as f32;
                let sample = |k: usize| {
                    if k >= front.len {
                        return [0.0; 2];
                    }
                    let i = if front.speed < 0.0 {
                        front.len - 1 - k
                    } else {
                        k
                    };
                    front.audio[i]
                };
                let (a, b) = (sample(k), sample(k + 1));
                let edge = (self.played + 1).min(self.grain - self.played);
                let gain = (edge as f32 / self.fade as f32).min(1.0);
                put(frame, [0, 1].map(|c| (a[c] + (b[c] - a[c]) * t) * gain));
                self.played += 1;
            }
        }
        let now = self.front.at as u64;
        self.reported = Some(now);
        transport.advance(at, now);
    }
}
