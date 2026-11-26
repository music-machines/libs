# audio-kit

Shared audio libraries for the music-machines apps. The APIs are not stable yet,
and nothing is published to crates.io or npm.

| Crate | Contents |
|---|---|
| `ak-core` | `AudioClip`, the `SampleSource` trait, waveform peak pyramids |
| `ak-playback` | Render graph node that plays clips placed on a timeline |
| `ak-testing` | Allocation counter for audio-thread tests |
| `ak-dsp` | Allocation-free DSP primitives: oscillator, biquad, compressor |
| `ak-graph` | Real-time render graph. `Node` is the block processing interface |
| `ak-media` | Decoding through Symphonia into in-memory stereo clips, band-limited resampling, ffmpeg encoding, content-addressed asset store |
| `ak-engine` | Device output through cpal, transport, wait-free graph swap |
| `ak-rpc` | Line-delimited JSON-RPC server over stdio or a unix socket |

| TS package | Contents |
|---|---|
| `@ak/rpc` | Typed client for `ak-rpc`; `@ak/rpc/node` runs a server as a stdio sidecar |
| `@ak/waveform` | Waveform peak cache and canvas drawing, with no time base |

The TS packages ship as TypeScript source, so there is no build step.

Dependencies only go one way: apps use these crates, and nothing here depends on an app.

```
nix develop      # or `direnv allow`
just check
```

## Licence

[MPL-2.0](LICENSE).
