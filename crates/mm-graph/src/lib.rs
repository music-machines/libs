//! Render graph: built on a non-RT thread, executed on the audio thread.
//!
//! `GraphBuilder` is the editable form. `compile` validates it (cycle check),
//! topologically sorts it, and pre-allocates every buffer. `Compiled::process`
//! then runs with no allocation, locking, or blocking.

use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicU32, Ordering};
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
    edges: Vec<(usize, usize)>,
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
        self.edges.push((from.0, to.0));
    }

    /// Validate, sort, and allocate. `output` is the node whose result is the graph output.
    pub fn compile(self, output: NodeId, max_block: usize) -> Result<Compiled, GraphError> {
        let n = self.nodes.len();
        if output.0 >= n || self.edges.iter().any(|&(a, b)| a >= n || b >= n) {
            return Err(GraphError::UnknownNode);
        }

        // Kahn's algorithm.
        let mut indeg = vec![0usize; n];
        let mut adj = vec![Vec::new(); n];
        for &(a, b) in &self.edges {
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

        let mut inputs_of = vec![Vec::new(); n];
        for &(a, b) in &self.edges {
            inputs_of[b].push(a);
        }

        Ok(Compiled {
            nodes: self.nodes,
            order,
            inputs_of,
            ins: (0..n).map(|_| Buf::new(max_block)).collect(),
            outs: (0..n).map(|_| Buf::new(max_block)).collect(),
            output: output.0,
            max_block,
        })
    }
}

pub struct Compiled {
    nodes: Vec<Box<dyn Node>>,
    order: Vec<usize>,
    inputs_of: Vec<Vec<usize>>,
    ins: Vec<Buf>,
    outs: Vec<Buf>,
    output: usize,
    max_block: usize,
}

impl Compiled {
    pub fn max_block(&self) -> usize {
        self.max_block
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
        for &i in &self.order {
            self.ins[i].clear(frames);
            for &src in &self.inputs_of[i] {
                // `src` precedes `i` in topological order, so its output is final.
                let (ins, outs) = (&mut self.ins, &self.outs);
                ins[i].add(&outs[src], frames);
            }
            self.nodes[i].process_at(position, &self.ins[i], &mut self.outs[i], frames);
        }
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

/// Reads the loudest sample seen since the last `take`. Shared between the
/// audio thread (which writes) and the UI (which reads), with no locks.
#[derive(Clone, Default)]
pub struct MeterHandle(Arc<AtomicU32>);

impl MeterHandle {
    pub fn new() -> Self {
        Self::default()
    }

    /// Raise the stored peak to at least `peak` (linear, non-negative).
    /// Non-finite values are ignored. Real-time safe.
    pub fn record(&self, peak: f32) {
        // Non-negative floats order the same as their bit patterns, so an
        // integer max is a float max.
        if peak.is_finite() && peak >= 0.0 {
            self.0.fetch_max(peak.to_bits(), Ordering::Relaxed);
        }
    }

    /// Peak absolute sample value (linear) since the previous call, then reset.
    pub fn take(&self) -> f32 {
        f32::from_bits(self.0.swap(0, Ordering::Relaxed))
    }
}

/// Passes audio through unchanged while recording its peak level.
pub struct PeakMeter {
    peak: MeterHandle,
}

impl PeakMeter {
    pub fn new(handle: MeterHandle) -> Self {
        Self { peak: handle }
    }
}

impl Node for PeakMeter {
    fn process(&mut self, input: &Buf, out: &mut Buf, frames: usize) {
        let mut peak = 0.0f32;
        for i in 0..frames {
            let (l, r) = (input.l[i], input.r[i]);
            out.l[i] = l;
            out.r[i] = r;
            peak = peak.max(l.abs()).max(r.abs());
        }
        self.peak.record(peak);
    }
}

// Compiles the README's Rust examples as part of `cargo test`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
