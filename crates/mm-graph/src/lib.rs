//! Render graph: built on a non-RT thread, executed on the audio thread.
//!
//! `GraphBuilder` is the editable form. `compile` validates it (cycle check),
//! topologically sorts it, and pre-allocates every buffer. `Compiled::process`
//! then runs with no allocation, locking, or blocking.
//!
//! # Delay compensation
//!
//! A node may delay what passes through it ([`Node::latency`]). Wherever paths
//! of different latency meet, the shorter ones are delayed to match, so that
//! everything summed together left the sources at the same time. The graph's
//! output then lags the timeline by [`Compiled::latency`] frames. Nodes are told
//! the timeline position of the audio they are given, not of the block, so
//! whatever follows the timeline (automation, say) stays in step. Latencies are
//! read every block, so one that changes while playing is followed at once.

use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;

/// Planar stereo block.
#[derive(Clone)]
pub struct Buf {
    pub l: Vec<f32>,
    pub r: Vec<f32>,
}

impl Buf {
    fn new(n: usize) -> Self {
        Self {
            l: vec![0.0; n],
            r: vec![0.0; n],
        }
    }
    fn clear(&mut self, n: usize) {
        self.l[..n].fill(0.0);
        self.r[..n].fill(0.0);
    }
    fn add(&mut self, other: &Buf, n: usize) {
        for (d, s) in self.l[..n].iter_mut().zip(&other.l[..n]) {
            *d += *s;
        }
        for (d, s) in self.r[..n].iter_mut().zip(&other.r[..n]) {
            *d += *s;
        }
    }
}

/// A processing unit. `input` is the sum of all upstream outputs (silence for sources).
/// Implementations must not allocate, lock, or block in `process`.
pub trait Node: Send {
    fn process(&mut self, input: &Buf, output: &mut Buf, frames: usize);

    /// Like `process`, but told where this block starts on the timeline (in
    /// frames). Nodes whose output depends on the playhead (clip players)
    /// override this; the default ignores the position.
    fn process_at(&mut self, _position: u64, input: &Buf, output: &mut Buf, frames: usize) {
        self.process(input, output, frames);
    }

    /// Like `process_at`, for a node with a sidechain (see
    /// [`GraphBuilder::connect_key`]): `key` is the sum of what is connected to
    /// that, delayed to line up with `input`. Only nodes with a key connection
    /// are called this way; the default ignores it.
    fn process_keyed(
        &mut self,
        position: u64,
        input: &Buf,
        _key: &Buf,
        output: &mut Buf,
        frames: usize,
    ) {
        self.process_at(position, input, output, frames);
    }

    /// Frames by which this node delays what passes through it, now. A source
    /// that answers late (an instrument with lookahead) reports it too. Must be
    /// real-time safe.
    fn latency(&self) -> usize {
        0
    }

    /// Told before each block how many frames later this node's output is
    /// heard at the graph's output, for nodes that report on what they see,
    /// such as meters.
    fn set_downstream_latency(&mut self, _frames: usize) {}

    /// Told before each block how many of its first frames are from before the
    /// timeline starts, which only happens behind a delay: the position given
    /// to [`Node::process_at`] is then 0, and belongs to the frame that many in.
    fn set_preroll(&mut self, _frames: usize) {}
}

/// The longest path difference a delay line can be made for.
const MAX_DELAY: usize = 1 << 22;
/// Room every delay line has, so that a latency can grow while playing.
const MIN_CAPACITY: usize = 1 << 15;

/// Delays one edge into a summing node.
struct DelayLine {
    l: Vec<f32>,
    r: Vec<f32>,
    write: usize,
}

impl DelayLine {
    fn new(needed: usize) -> Self {
        let len = (needed.min(MAX_DELAY / 2) * 2)
            .max(MIN_CAPACITY)
            .next_power_of_two();
        Self {
            l: vec![0.0; len],
            r: vec![0.0; len],
            write: 0,
        }
    }

    /// Add `src`, `delay` frames late, to `dst`. False if the line is too short
    /// for that, in which case it delays as far as it can.
    fn add(&mut self, src: &Buf, dst: &mut Buf, delay: usize, n: usize) -> bool {
        let mask = self.l.len() - 1;
        let held = delay.min(mask);
        for i in 0..n {
            let at = self.write.wrapping_add(i);
            self.l[at & mask] = src.l[i];
            self.r[at & mask] = src.r[i];
            let from = at.wrapping_sub(held) & mask;
            dst.l[i] += self.l[from];
            dst.r[i] += self.r[from];
        }
        self.write = self.write.wrapping_add(n);
        held == delay
    }

    fn clear(&mut self) {
        self.l.fill(0.0);
        self.r.fill(0.0);
    }
}

struct Edge {
    from: usize,
    /// Into the node's sidechain rather than its input.
    key: bool,
    /// Only edges into nodes with several inputs ever need one.
    delay: Option<DelayLine>,
}

#[derive(Default)]
struct LatencyShared {
    total: AtomicUsize,
    short: AtomicBool,
}

/// Reads a graph's latency from another thread, also after the graph has been
/// handed to the audio thread.
#[derive(Clone, Default)]
pub struct LatencyHandle(Arc<LatencyShared>);

impl LatencyHandle {
    /// Frames the graph's output lags the timeline.
    pub fn frames(&self) -> usize {
        self.0.total.load(Ordering::Relaxed)
    }

    /// Whether some latency has outgrown a delay line, so that paths are no
    /// longer aligned. Compiling the graph again fixes it.
    pub fn is_short(&self) -> bool {
        self.0.short.load(Ordering::Relaxed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NodeId(usize);

#[derive(Debug, PartialEq, Eq)]
pub enum GraphError {
    Cycle,
    UnknownNode,
    BlockTooLarge,
}

impl fmt::Display for GraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GraphError::Cycle => write!(f, "graph contains a cycle"),
            GraphError::UnknownNode => write!(f, "edge refers to an unknown node"),
            GraphError::BlockTooLarge => write!(f, "block larger than compiled maximum"),
        }
    }
}
impl std::error::Error for GraphError {}

#[derive(Default)]
pub struct GraphBuilder {
    nodes: Vec<Box<dyn Node>>,
    edges: Vec<(usize, usize, bool)>,
}

impl GraphBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, node: impl Node + 'static) -> NodeId {
        self.nodes.push(Box::new(node));
        NodeId(self.nodes.len() - 1)
    }

    /// Route `from`'s output into `to`'s input.
    pub fn connect(&mut self, from: NodeId, to: NodeId) {
        self.edges.push((from.0, to.0, false));
    }

    /// Route `from`'s output into `to`'s sidechain, which the node is given
    /// apart from its input ([`Node::process_keyed`]). It counts like any other
    /// connection for loops and for delay compensation: input and sidechain
    /// reach the node in step, whichever path is slower.
    pub fn connect_key(&mut self, from: NodeId, to: NodeId) {
        self.edges.push((from.0, to.0, true));
    }

    /// Validate, sort, and allocate. `output` is the node whose result is the graph output.
    pub fn compile(self, output: NodeId, max_block: usize) -> Result<Compiled, GraphError> {
        let n = self.nodes.len();
        if output.0 >= n || self.edges.iter().any(|&(a, b, _)| a >= n || b >= n) {
            return Err(GraphError::UnknownNode);
        }

        // Kahn's algorithm.
        let mut indeg = vec![0usize; n];
        let mut adj = vec![Vec::new(); n];
        for &(a, b, _) in &self.edges {
            adj[a].push(b);
            indeg[b] += 1;
        }
        let mut q: VecDeque<usize> = (0..n).filter(|&i| indeg[i] == 0).collect();
        let mut order = Vec::with_capacity(n);
        while let Some(i) = q.pop_front() {
            order.push(i);
            for &j in &adj[i] {
                indeg[j] -= 1;
                if indeg[j] == 0 {
                    q.push_back(j);
                }
            }
        }
        if order.len() != n {
            return Err(GraphError::Cycle);
        }

        let mut inputs_of: Vec<Vec<Edge>> = (0..n).map(|_| Vec::new()).collect();
        let mut keys: Vec<Option<Buf>> = (0..n).map(|_| None).collect();
        for &(a, b, key) in &self.edges {
            inputs_of[b].push(Edge {
                from: a,
                key,
                delay: None,
            });
            if key && keys[b].is_none() {
                keys[b] = Some(Buf::new(max_block));
            }
        }

        let mut compiled = Compiled {
            nodes: self.nodes,
            order,
            inputs_of,
            ins: (0..n).map(|_| Buf::new(max_block)).collect(),
            keys,
            outs: (0..n).map(|_| Buf::new(max_block)).collect(),
            arrival: vec![0; n],
            leaving: vec![0; n],
            latency: LatencyHandle::default(),
            output: output.0,
            max_block,
        };
        compiled.update_latency();
        for (node, edges) in compiled.inputs_of.iter_mut().enumerate() {
            if edges.len() > 1 {
                for edge in edges {
                    let needed = compiled.arrival[node] - compiled.leaving[edge.from];
                    edge.delay = Some(DelayLine::new(needed));
                }
            }
        }
        Ok(compiled)
    }
}

pub struct Compiled {
    nodes: Vec<Box<dyn Node>>,
    order: Vec<usize>,
    inputs_of: Vec<Vec<Edge>>,
    ins: Vec<Buf>,
    /// The sidechain of each node that has one.
    keys: Vec<Option<Buf>>,
    outs: Vec<Buf>,
    /// Latency of what each node is given, and of what it puts out.
    arrival: Vec<usize>,
    leaving: Vec<usize>,
    latency: LatencyHandle,
    output: usize,
    max_block: usize,
}

impl Compiled {
    pub fn max_block(&self) -> usize {
        self.max_block
    }

    /// Frames the output lags the timeline, as of the last block (or
    /// [`Compiled::update_latency`]).
    pub fn latency(&self) -> usize {
        self.leaving[self.output]
    }

    pub fn latency_handle(&self) -> LatencyHandle {
        self.latency.clone()
    }

    /// Read every node's latency again and return the graph's. Processing does
    /// this itself. Real-time safe.
    pub fn update_latency(&mut self) -> usize {
        for &i in &self.order {
            let arrival = self.inputs_of[i]
                .iter()
                .map(|e| self.leaving[e.from])
                .max()
                .unwrap_or(0);
            self.arrival[i] = arrival;
            self.leaving[i] = arrival + self.nodes[i].latency();
        }
        let total = self.latency();
        self.latency.0.total.store(total, Ordering::Relaxed);
        total
    }

    /// Forget the audio held in the delay lines, for when the position jumps.
    /// (What the nodes themselves hold is theirs.) Real-time safe.
    pub fn flush_delays(&mut self) {
        for edge in self.inputs_of.iter_mut().flatten() {
            if let Some(line) = &mut edge.delay {
                line.clear();
            }
        }
    }

    /// Run one block with no timeline position (free-running sources only).
    pub fn process(&mut self, frames: usize) -> Result<&Buf, GraphError> {
        self.process_at(0, frames)
    }

    /// Run one block that starts at `position` frames on the timeline.
    /// Returns the output node's buffer. Real-time safe.
    pub fn process_at(&mut self, position: u64, frames: usize) -> Result<&Buf, GraphError> {
        if frames > self.max_block {
            return Err(GraphError::BlockTooLarge);
        }
        let total = self.update_latency();
        let mut short = false;
        for &i in &self.order {
            self.ins[i].clear(frames);
            if let Some(key) = &mut self.keys[i] {
                key.clear(frames);
            }
            for edge in &mut self.inputs_of[i] {
                // The source precedes `i` in topological order, so its output is final.
                let source = &self.outs[edge.from];
                let to = match &mut self.keys[i] {
                    Some(key) if edge.key => key,
                    _ => &mut self.ins[i],
                };
                match &mut edge.delay {
                    Some(line) => {
                        let delay = self.arrival[i] - self.leaving[edge.from];
                        short |= !line.add(source, to, delay, frames);
                    }
                    None => to.add(source, frames),
                }
            }
            let node = &mut self.nodes[i];
            node.set_downstream_latency(total.saturating_sub(self.leaving[i]));
            let arrival = self.arrival[i] as u64;
            let at = position.saturating_sub(arrival);
            node.set_preroll(arrival.saturating_sub(position).min(frames as u64) as usize);
            match &self.keys[i] {
                Some(key) => node.process_keyed(at, &self.ins[i], key, &mut self.outs[i], frames),
                None => node.process_at(at, &self.ins[i], &mut self.outs[i], frames),
            }
        }
        self.latency.0.short.store(short, Ordering::Relaxed);
        Ok(&self.outs[self.output])
    }
}

// ---- Built-in nodes ----

/// Sine source, same signal on both channels.
pub struct SineSource {
    osc: mm_dsp::Sine,
    gain: f32,
}

impl SineSource {
    pub fn new(freq: f32, sample_rate: f32, gain: f32) -> Self {
        Self {
            osc: mm_dsp::Sine::new(freq, sample_rate),
            gain,
        }
    }
}

impl Node for SineSource {
    fn process(&mut self, _in: &Buf, out: &mut Buf, frames: usize) {
        for i in 0..frames {
            let s = self.osc.tick() * self.gain;
            out.l[i] = s;
            out.r[i] = s;
        }
    }
}

/// Constant gain.
pub struct Gain(pub f32);

impl Node for Gain {
    fn process(&mut self, input: &Buf, out: &mut Buf, frames: usize) {
        for i in 0..frames {
            out.l[i] = input.l[i] * self.0;
            out.r[i] = input.r[i] * self.0;
        }
    }
}

/// Passes the summed input through (use as a bus or master).
pub struct Bus;

impl Node for Bus {
    fn process(&mut self, input: &Buf, out: &mut Buf, frames: usize) {
        out.l[..frames].copy_from_slice(&input.l[..frames]);
        out.r[..frames].copy_from_slice(&input.r[..frames]);
    }
}

/// Sets a pan position from another thread, with no locks. Cloning gives
/// another handle to the same position.
#[derive(Clone)]
pub struct PanHandle(Arc<AtomicU32>);

impl PanHandle {
    /// Start at `pan`: -1.0 is hard left, 0.0 centre, 1.0 hard right.
    pub fn new(pan: f32) -> Self {
        Self(Arc::new(AtomicU32::new(pan.to_bits())))
    }

    /// Move to `pan`. The node ramps there, so this is safe to call at any
    /// rate. Real-time safe.
    pub fn set(&self, pan: f32) {
        self.0.store(pan.to_bits(), Ordering::Relaxed);
    }

    /// The position last set.
    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
}

/// How long [`Pan`] takes to move to a new position, in milliseconds.
pub const PAN_RAMP_MS: f32 = 10.0;

/// Stereo balance: turns the far side down and never boosts anything. See
/// [`mm_dsp::balance_gains`] for the law. The position is read from a
/// [`PanHandle`] once per block and the gains ramp to it over
/// [`PAN_RAMP_MS`], carrying on across blocks, so moving it never clicks.
pub struct Pan {
    handle: PanHandle,
    panner: mm_dsp::Panner,
}

impl Pan {
    pub fn new(handle: PanHandle, sample_rate: f32) -> Self {
        let panner = mm_dsp::Panner::new(handle.get(), sample_rate, PAN_RAMP_MS);
        Self { handle, panner }
    }
}

impl Node for Pan {
    fn process(&mut self, input: &Buf, out: &mut Buf, frames: usize) {
        self.panner.set_pan(self.handle.get());
        for i in 0..frames {
            (out.l[i], out.r[i]) = self.panner.tick(input.l[i], input.r[i]);
        }
    }
}

struct FaderShared {
    gain: AtomicU32,
    pan: AtomicU32,
}

/// Sets a [`Fader`]'s gain and pan from another thread, with no locks. Cloning
/// gives another handle to the same fader.
#[derive(Clone)]
pub struct FaderHandle(Arc<FaderShared>);

impl FaderHandle {
    /// `gain` is linear (1.0 is unity); `pan` is -1.0 (left) to 1.0 (right).
    pub fn new(gain: f32, pan: f32) -> Self {
        Self(Arc::new(FaderShared {
            gain: AtomicU32::new(gain.to_bits()),
            pan: AtomicU32::new(pan.to_bits()),
        }))
    }

    /// Move to a new gain and pan. The node ramps there. Real-time safe.
    pub fn set(&self, gain: f32, pan: f32) {
        self.0.gain.store(gain.to_bits(), Ordering::Relaxed);
        self.0.pan.store(pan.to_bits(), Ordering::Relaxed);
    }

    /// The `(gain, pan)` last set.
    pub fn get(&self) -> (f32, f32) {
        (
            f32::from_bits(self.0.gain.load(Ordering::Relaxed)),
            f32::from_bits(self.0.pan.load(Ordering::Relaxed)),
        )
    }
}

/// A channel fader: gain and balance in one node, both set through a
/// [`FaderHandle`]. The balance law is [`mm_dsp::balance_gains`]; the gain
/// multiplies both sides. A change is read once per block and the two side
/// gains ramp to it in a straight line over [`PAN_RAMP_MS`], carrying on across
/// blocks, so the result does not depend on the block size and never clicks.
pub struct Fader {
    handle: FaderHandle,
    panner: mm_dsp::Panner,
}

impl Fader {
    pub fn new(handle: FaderHandle, sample_rate: f32) -> Self {
        let (gain, pan) = handle.get();
        let panner = mm_dsp::Panner::with_gain(gain, pan, sample_rate, PAN_RAMP_MS);
        Self { handle, panner }
    }
}

impl Node for Fader {
    fn process(&mut self, input: &Buf, out: &mut Buf, frames: usize) {
        let (gain, pan) = self.handle.get();
        self.panner.set_gain_and_pan(gain, pan);
        for i in 0..frames {
            (out.l[i], out.r[i]) = self.panner.tick(input.l[i], input.r[i]);
        }
    }
}

/// What a meter saw since it was last read: left then right, linear.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StereoLevel {
    /// The loudest sample.
    pub peak: [f32; 2],
    /// The RMS of the loudest block.
    pub rms: [f32; 2],
}

/// Reads the levels seen since the last `take`. Shared between the audio thread
/// (which writes) and the UI (which reads), with no locks.
#[derive(Clone, Default)]
pub struct MeterHandle(Arc<[AtomicU32; 4]>);

impl MeterHandle {
    pub fn new() -> Self {
        Self::default()
    }

    /// Raise the stored peak of both sides to at least `peak` (linear,
    /// non-negative). Non-finite values are ignored. Real-time safe.
    pub fn record(&self, peak: f32) {
        self.raise(0, peak);
        self.raise(1, peak);
    }

    /// Raise the stored peaks and mean squares to at least these. Real-time safe.
    fn record_block(&self, block: [f32; 4]) {
        for (at, value) in block.into_iter().enumerate() {
            self.raise(at, value);
        }
    }

    fn raise(&self, at: usize, value: f32) {
        // Non-negative floats order the same as their bit patterns, so an
        // integer max is a float max.
        if value.is_finite() && value >= 0.0 {
            self.0[at].fetch_max(value.to_bits(), Ordering::Relaxed);
        }
    }

    /// Peak absolute sample value (linear) of either side since the previous
    /// call, then reset.
    pub fn take(&self) -> f32 {
        let level = self.take_stereo();
        level.peak[0].max(level.peak[1])
    }

    /// Both sides' peak and RMS since the previous call, then reset.
    pub fn take_stereo(&self) -> StereoLevel {
        let [l, r, square_l, square_r] =
            std::array::from_fn(|at| f32::from_bits(self.0[at].swap(0, Ordering::Relaxed)));
        StereoLevel {
            peak: [l, r],
            rms: [f32::sqrt(square_l), f32::sqrt(square_r)],
        }
    }
}

/// Blocks a meter can hold back.
const HELD_PEAKS: usize = 512;

/// Passes audio through unchanged while recording its peak level. Where the
/// audio is heard later ([`Node::set_downstream_latency`]), so is the peak.
pub struct PeakMeter {
    peak: MeterHandle,
    /// Peaks waiting to be heard, with the frame count they are due at.
    held: [(u64, [f32; 4]); HELD_PEAKS],
    first: usize,
    len: usize,
    clock: u64,
    wait: usize,
}

impl PeakMeter {
    pub fn new(handle: MeterHandle) -> Self {
        Self {
            peak: handle,
            held: [(0, [0.0; 4]); HELD_PEAKS],
            first: 0,
            len: 0,
            clock: 0,
            wait: 0,
        }
    }

    fn release(&mut self) {
        self.peak.record_block(self.held[self.first].1);
        self.first = (self.first + 1) % HELD_PEAKS;
        self.len -= 1;
    }
}

impl Node for PeakMeter {
    fn process(&mut self, input: &Buf, out: &mut Buf, frames: usize) {
        let (mut peak, mut square) = ([0.0f32; 2], [0.0f32; 2]);
        for i in 0..frames {
            let (l, r) = (input.l[i], input.r[i]);
            out.l[i] = l;
            out.r[i] = r;
            peak = [peak[0].max(l.abs()), peak[1].max(r.abs())];
            square = [square[0] + l * l, square[1] + r * r];
        }
        let count = frames.max(1) as f32;
        if self.len == HELD_PEAKS {
            self.release();
        }
        let due = self.clock + self.wait as u64;
        self.held[(self.first + self.len) % HELD_PEAKS] = (
            due,
            [peak[0], peak[1], square[0] / count, square[1] / count],
        );
        self.len += 1;
        self.clock += frames as u64;
        while self.len > 0 && self.held[self.first].0 < self.clock {
            self.release();
        }
    }

    fn set_downstream_latency(&mut self, frames: usize) {
        self.wait = frames;
    }
}

/// What a [`LoudnessMeter`] has measured, shared with the thread that reads it.
#[derive(Clone)]
pub struct LoudnessHandle(Arc<LoudnessShared>);

struct LoudnessShared {
    momentary: AtomicU32,
    short_term: AtomicU32,
    integrated: AtomicU32,
    true_peak: AtomicU32,
    reset: AtomicBool,
}

/// A reading of a [`LoudnessHandle`]: LUFS (negative infinity when silent) and the linear true peak.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoudnessReading {
    pub momentary: f32,
    pub short_term: f32,
    pub integrated: f32,
    pub true_peak: f32,
}

impl Default for LoudnessHandle {
    fn default() -> Self {
        let silent = f32::NEG_INFINITY.to_bits();
        Self(Arc::new(LoudnessShared {
            momentary: AtomicU32::new(silent),
            short_term: AtomicU32::new(silent),
            integrated: AtomicU32::new(silent),
            true_peak: AtomicU32::new(0),
            reset: AtomicBool::new(false),
        }))
    }
}

impl LoudnessHandle {
    pub fn new() -> Self {
        Self::default()
    }

    /// What was measured up to the last block.
    pub fn read(&self) -> LoudnessReading {
        let f = |a: &AtomicU32| f32::from_bits(a.load(Ordering::Relaxed));
        LoudnessReading {
            momentary: f(&self.0.momentary),
            short_term: f(&self.0.short_term),
            integrated: f(&self.0.integrated),
            true_peak: f(&self.0.true_peak),
        }
    }

    /// Have the meter start over, and read as silent at once, even while the
    /// graph is not running to notice.
    pub fn reset(&self) {
        self.0.reset.store(true, Ordering::Relaxed);
        let silent = f32::NEG_INFINITY.to_bits();
        for a in [&self.0.momentary, &self.0.short_term, &self.0.integrated] {
            a.store(silent, Ordering::Relaxed);
        }
        self.0.true_peak.store(0, Ordering::Relaxed);
    }
}

/// Passes audio through unchanged while measuring its loudness: see [`mm_dsp::Loudness`].
/// Build it off the audio thread; it allocates once.
pub struct LoudnessMeter {
    meter: mm_dsp::Loudness,
    handle: LoudnessHandle,
}

impl LoudnessMeter {
    pub fn new(handle: LoudnessHandle, sample_rate: u32) -> Self {
        Self {
            meter: mm_dsp::Loudness::new(sample_rate),
            handle,
        }
    }
}

impl Node for LoudnessMeter {
    fn process(&mut self, input: &Buf, out: &mut Buf, frames: usize) {
        out.l[..frames].copy_from_slice(&input.l[..frames]);
        out.r[..frames].copy_from_slice(&input.r[..frames]);
        let shared = &self.handle.0;
        if shared.reset.swap(false, Ordering::Relaxed) {
            self.meter.reset();
        }
        self.meter.process(&input.l[..frames], &input.r[..frames]);
        let put = |a: &AtomicU32, x: f32| a.store(x.to_bits(), Ordering::Relaxed);
        put(&shared.momentary, self.meter.momentary());
        put(&shared.short_term, self.meter.short_term());
        put(&shared.integrated, self.meter.integrated());
        put(&shared.true_peak, self.meter.true_peak());
    }
}

#[cfg(test)]
mod spectrum_tests {
    use super::*;

    #[test]
    fn the_meter_passes_audio_and_publishes_the_bands() {
        let handle = SpectrumHandle::new();
        assert!(handle
            .read()
            .iter()
            .all(|&v| v == mm_dsp::SPECTRUM_FLOOR_DB));
        let mut meter = SpectrumMeter::new(handle.clone(), 48_000);
        let mut input = Buf::new(512);
        for i in 0..512 {
            input.l[i] = 0.5 * (std::f32::consts::TAU * 1000.0 * i as f32 / 48_000.0).sin();
            input.r[i] = input.l[i];
        }
        let mut out = Buf::new(512);
        for _ in 0..8 {
            meter.process(&input, &mut out, 512);
        }
        assert_eq!(out.l[..512], input.l[..512]);
        assert!(handle.read().iter().any(|&v| v > -10.0));
        handle.reset();
        assert!(handle
            .read()
            .iter()
            .all(|&v| v == mm_dsp::SPECTRUM_FLOOR_DB));
        meter.process(&Buf::new(512), &mut out, 512);
        assert!(handle
            .read()
            .iter()
            .all(|&v| v == mm_dsp::SPECTRUM_FLOOR_DB));
    }
}

/// What a [`SpectrumMeter`] sees, shared with the thread that reads it.
#[derive(Clone)]
pub struct SpectrumHandle(Arc<SpectrumShared>);

struct SpectrumShared {
    bands: [AtomicU32; mm_dsp::SPECTRUM_BANDS],
    reset: AtomicBool,
}

impl Default for SpectrumHandle {
    fn default() -> Self {
        let floor = mm_dsp::SPECTRUM_FLOOR_DB.to_bits();
        Self(Arc::new(SpectrumShared {
            bands: std::array::from_fn(|_| AtomicU32::new(floor)),
            reset: AtomicBool::new(false),
        }))
    }
}

impl SpectrumHandle {
    pub fn new() -> Self {
        Self::default()
    }

    /// The level of each band in dB below full scale, as of the last block:
    /// see [`mm_dsp::band_edges`] for where the bands are.
    pub fn read(&self) -> [f32; mm_dsp::SPECTRUM_BANDS] {
        std::array::from_fn(|i| f32::from_bits(self.0.bands[i].load(Ordering::Relaxed)))
    }

    /// Clear what the analyser has heard, and read as silent at once, even
    /// while the graph is not running to notice.
    pub fn reset(&self) {
        self.0.reset.store(true, Ordering::Relaxed);
        let floor = mm_dsp::SPECTRUM_FLOOR_DB.to_bits();
        for slot in &self.0.bands {
            slot.store(floor, Ordering::Relaxed);
        }
    }
}

/// Passes audio through unchanged while analysing its spectrum: see [`mm_dsp::Spectrum`].
/// Build it off the audio thread; it allocates once.
pub struct SpectrumMeter {
    spectrum: mm_dsp::Spectrum,
    handle: SpectrumHandle,
}

impl SpectrumMeter {
    pub fn new(handle: SpectrumHandle, sample_rate: u32) -> Self {
        Self {
            spectrum: mm_dsp::Spectrum::new(sample_rate),
            handle,
        }
    }
}

impl Node for SpectrumMeter {
    fn process(&mut self, input: &Buf, out: &mut Buf, frames: usize) {
        out.l[..frames].copy_from_slice(&input.l[..frames]);
        out.r[..frames].copy_from_slice(&input.r[..frames]);
        if self.handle.0.reset.swap(false, Ordering::Relaxed) {
            self.spectrum.reset();
        }
        self.spectrum
            .process(&input.l[..frames], &input.r[..frames]);
        for (slot, level) in self.handle.0.bands.iter().zip(self.spectrum.levels()) {
            slot.store(level.to_bits(), Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;

    /// One sample of 1.0 at the start of the timeline.
    struct Click(bool);
    impl Node for Click {
        fn process(&mut self, _: &Buf, out: &mut Buf, frames: usize) {
            out.l[..frames].fill(0.0);
            out.r[..frames].fill(0.0);
            if !self.0 {
                out.l[0] = 1.0;
                self.0 = true;
            }
        }
    }

    struct Late {
        held: VecDeque<f32>,
    }
    impl Node for Late {
        fn process(&mut self, input: &Buf, out: &mut Buf, frames: usize) {
            for i in 0..frames {
                self.held.push_back(input.l[i]);
                out.l[i] = self.held.pop_front().unwrap();
                out.r[i] = 0.0;
            }
        }
        fn latency(&self) -> usize {
            100
        }
    }

    /// Puts its input on the left and its sidechain on the right.
    struct Both;
    impl Node for Both {
        fn process(&mut self, _: &Buf, _: &mut Buf, _: usize) {
            panic!("a keyed node is called with its key");
        }
        fn process_keyed(&mut self, _: u64, input: &Buf, key: &Buf, out: &mut Buf, frames: usize) {
            out.l[..frames].copy_from_slice(&input.l[..frames]);
            out.r[..frames].copy_from_slice(&key.l[..frames]);
        }
    }

    fn peaks(main_late: bool, key_late: bool) -> (Option<usize>, Option<usize>, usize) {
        let mut g = GraphBuilder::new();
        let node = g.add(Both);
        for (late, key) in [(main_late, false), (key_late, true)] {
            let mut from = g.add(Click(false));
            if late {
                let delay = g.add(Late {
                    held: vec![0.0; 100].into(),
                });
                g.connect(from, delay);
                from = delay;
            }
            if key {
                g.connect_key(from, node);
            } else {
                g.connect(from, node);
            }
        }
        let mut graph = g.compile(node, 64).unwrap();
        let (mut l, mut r) = (Vec::new(), Vec::new());
        for block in 0..4 {
            let out = graph.process_at(block * 64, 64).unwrap();
            l.extend_from_slice(&out.l[..64]);
            r.extend_from_slice(&out.r[..64]);
        }
        let at = |v: &[f32]| v.iter().position(|&x| x > 0.5);
        (at(&l), at(&r), graph.latency())
    }

    #[test]
    fn input_and_sidechain_arrive_in_step() {
        assert_eq!(peaks(false, false), (Some(0), Some(0), 0));
        assert_eq!(peaks(false, true), (Some(100), Some(100), 100));
        assert_eq!(peaks(true, false), (Some(100), Some(100), 100));
    }

    #[test]
    fn a_loop_through_a_sidechain_is_refused() {
        let mut g = GraphBuilder::new();
        let a = g.add(Bus);
        let b = g.add(Bus);
        g.connect(a, b);
        g.connect_key(b, a);
        assert!(matches!(g.compile(b, 64), Err(GraphError::Cycle)));
    }
}

// Compiles the README's Rust examples as part of `cargo test`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

#[cfg(test)]
mod loudness_tests {
    use super::*;

    #[test]
    fn a_loudness_meter_passes_audio_and_reports_what_it_heard() {
        let handle = LoudnessHandle::new();
        let mut meter = LoudnessMeter::new(handle.clone(), 48_000);
        assert_eq!(handle.read().integrated, f32::NEG_INFINITY);
        let n = 480;
        let mut input = Buf::new(n);
        let a = 10f32.powf(-23.0 / 20.0);
        let mut out = Buf::new(n);
        let mut at = 0usize;
        for _ in 0..(48_000 * 6 / n) {
            for i in 0..n {
                let x = a * (std::f32::consts::TAU * 997.0 * (at + i) as f32 / 48_000.0).sin();
                (input.l[i], input.r[i]) = (x, x);
            }
            at += n;
            meter.process(&input, &mut out, n);
            assert_eq!(out.l, input.l);
        }
        let r = handle.read();
        assert!((r.momentary + 23.0).abs() < 0.1, "{r:?}");
        assert!((r.short_term + 23.0).abs() < 0.1, "{r:?}");
        assert!((r.integrated + 23.0).abs() < 0.1, "{r:?}");
        assert!((r.true_peak - a).abs() < 0.01, "{r:?}");
        handle.reset();
        assert_eq!(handle.read().integrated, f32::NEG_INFINITY, "at once");
        meter.process(&input, &mut out, n);
        assert_eq!(handle.read().integrated, f32::NEG_INFINITY);
    }
}
