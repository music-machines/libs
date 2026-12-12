# mm-graph

A real-time audio render graph. Build it on an ordinary thread with
`GraphBuilder`. `compile` rejects cycles and allocates the buffers, and
processing the compiled graph then allocates nothing.

Audio is planar stereo. A node's input is the sum of everything connected to it.
To add your own processing, implement `Node`; `process` must not allocate, lock
or block.

```rust
use mm_graph::{Gain, GraphBuilder, SineSource};

fn main() -> Result<(), mm_graph::GraphError> {
    let mut graph = GraphBuilder::new();
    let tone = graph.add(SineSource::new(440.0, 48_000.0, 0.5));
    let gain = graph.add(Gain(0.5));
    graph.connect(tone, gain);

    let mut compiled = graph.compile(gain, 512)?;
    let block = compiled.process(512)?;
    assert!(block.l.iter().all(|sample| sample.abs() <= 0.25));
    Ok(())
}
```

Built-in nodes: `SineSource`, `Gain`, `Bus`, `PeakMeter`, `Pan` and `Fader`. `Pan` is a
stereo balance that turns the far side down and never boosts, with its position
set from any thread through a `PanHandle`. Changes ramp over 10 ms, so they do
not click. `Fader` is `Pan` plus a gain, set together through a `FaderHandle`, for
a channel strip. The law is documented in [`mm-dsp`](../mm-dsp/README.md#pan-law).

To play clips on a timeline, add a `ClipPlayer` from `mm-playback` and call
`process_at` with the playhead. To hear a graph, see
[`mm-engine`](../mm-engine/README.md).
