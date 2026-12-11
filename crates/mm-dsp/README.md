# mm-dsp

Audio processing building blocks that are safe to run on the audio thread:
nothing here locks, blocks or allocates once it is built. The crate also builds
for `wasm32-unknown-unknown`.

| Type | What it does |
|---|---|
| `Sine` | Sine oscillator |
| `Biquad` | Low-pass, high-pass, peak and shelf filters |
| `Compressor` | Stereo-linked feed-forward compressor |
| `Delay` | Stereo feedback delay, up to 2 seconds (`MAX_DELAY_MS`) |
| `Reverb` | Stereo reverb: eight damped combs and four allpasses per channel |
| `Panner`, `balance_gains` | Stereo balance, with ramped changes |

`Delay` and `Reverb` allocate their buffers once, in `new`, so create them off
the audio thread. After that, `set`, `reset` and `tick` never allocate. A
`mm-testing` allocation test in `tests/rt_alloc.rs` checks this.

```rust
use mm_dsp::{Delay, Panner};

let mut delay = Delay::new(250.0, 0.4, 0.3, 48_000.0); // time ms, feedback, mix
let mut pan = Panner::new(0.0, 48_000.0, 10.0); // position, rate, ramp ms

pan.set_pan(-0.5);
let (l, r) = delay.tick(0.5, 0.5);
let (l, r) = pan.tick(l, r);
assert!(l.abs() <= 1.0 && r.abs() <= 1.0);
```

## Pan law

Panning is a *balance* law. A position `p` runs from -1.0 (hard left) through
0.0 (centre) to 1.0 (hard right), and

```text
left gain  = 1 - max(p, 0)
right gain = 1 + min(p, 0)
```

The near side is never changed and the far side is turned down in a straight
line until it is silent at the extreme, so nothing is ever boosted. A stereo
signal at centre passes through untouched, and a signal already on one side
keeps its image. Positions outside the range are clamped and a NaN is treated
as centre. A centred mono source panned hard to one side loses 6 dB of power
rather than keeping it constant.

When the position changes, `Panner` moves each gain in a straight line over the
ramp time you gave it. The ramp carries on across blocks whatever their size, and
changing the position again mid-ramp starts from the current gain, so there are
no clicks. In a graph, use `mm_graph::Pan` with a `PanHandle`.
