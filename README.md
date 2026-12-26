# libs

Audio libraries in Rust and TypeScript from
[music-machines](https://github.com/music-machines). Use them to:

- decode audio files, change their sample rate and export them
- play clips on a timeline through a real-time render graph, natively or in
  WebAssembly
- drive an audio engine from a separate UI over JSON-RPC
- draw waveforms in a browser or Electron app

The canonical public home of this project is
[tangled.org/openmusic.tngl.sh/libs](https://tangled.org/openmusic.tngl.sh/libs);
the GitHub repository is a mirror.

## Maturity

This is early software. APIs will change, and nothing is published to crates.io
or npm. Current limits:

- Audio is stereo. Mono is duplicated to both channels, and extra channels are
  dropped on decode.
- Decoding loads the whole file into memory.
- `mm-engine` plays audio but does not record it yet.
- Development and testing happen on Linux. macOS and Windows are untested.

## What's here

### Rust crates

| Task | Crate | Contents |
|---|---|---|
| Shared types | [`mm-core`](crates/mm-core) | `AudioClip`, the `SampleSource` trait, waveform peaks |
| Process audio | [`mm-dsp`](crates/mm-dsp/README.md) | Oscillator, biquad filter, compressor, delay, reverb, pan |
| | [`mm-stretch`](crates/mm-stretch) | Offline change of speed, tempo and pitch: a phase vocoder and a sinc resampler |
| | [`mm-graph`](crates/mm-graph/README.md) | Real-time render graph, with gain, pan and meter nodes |
| | [`mm-playback`](crates/mm-playback) | Graph nodes that play clips and a tempo-aware metronome on a timeline |
| Play MIDI | [`mm-midi`](crates/mm-midi/README.md) | MIDI clips, tempo map, `.mid` files, sample-accurate scheduler |
| | [`mm-synth`](crates/mm-synth/README.md) | Polyphonic subtractive synth, sampler and SoundFont (SF2) playback |
| | [`mm-midi-input`](crates/mm-midi-input/README.md) | MIDI device input with arrival times, and a mock source |
| Plugins | [`mm-plugin`](crates/mm-plugin/README.md) | CLAP, LV2 and VST3 hosting in a separate process, so a crash or hang only bypasses the plugin |
| Files | [`mm-media`](crates/mm-media/README.md) | Decoding, resampling, ffmpeg export, content-addressed asset store |
| Devices | [`mm-engine`](crates/mm-engine/README.md) | Output through cpal, transport, graph replacement during playback, an always-running graph for live playing |
| Connect a UI | [`mm-rpc`](crates/mm-rpc/README.md) | JSON-RPC server over stdio or a Unix socket |
| Test | [`mm-testing`](crates/mm-testing) | Allocation counter for real-time code |
| | [`mm-testdir`](crates/mm-testdir) | Temporary folders that are removed however a test ends |
| | [`mm-plugin-test`](crates/mm-plugin-test) | CLAP, LV2 and VST3 plugins with deliberate faults, for tests |

`mm-core`, `mm-dsp`, `mm-graph`, `mm-playback`, `mm-midi`, `mm-midi-input` and
`mm-synth` also build for `wasm32-unknown-unknown`.

How the crates depend on each other, leaving out development dependencies:

| Crate | Uses |
|---|---|
| `mm-playback` | `mm-core`, `mm-graph` |
| `mm-media` | `mm-core` |
| `mm-engine` | `mm-dsp`, `mm-graph` |
| `mm-graph` | `mm-dsp` |
| `mm-midi` | `mm-core`, `mm-graph` |
| `mm-synth` | `mm-core`, `mm-dsp`, `mm-midi` |
| `mm-midi-input` | `mm-midi` |
| `mm-plugin` | `mm-graph`, `mm-midi` |
| `mm-core`, `mm-dsp`, `mm-rpc`, `mm-stretch`, `mm-testing` | no other crate here |

### TypeScript packages

| Package | Contents |
|---|---|
| [`@mm/rpc`](packages/rpc/README.md) | Typed client for `mm-rpc`, plus a Node launcher for a server process |
| [`@mm/waveform`](packages/waveform/README.md) | Waveform peak cache and canvas drawing |
| [`@mm/audio-settings`](packages/audio-settings/README.md) | The audio and MIDI settings form the applications share |
| [`@mm/keys`](packages/keys/README.md) | The keyboard shortcuts the applications share |
| [`@mm/ui`](packages/ui/README.md) | Design tokens, themes, icons and base controls |

They ship as TypeScript source, so your toolchain has to compile them.

## Try it

With the [development environment](CONTRIBUTING.md#setup) set up, convert a file
using [the example program](crates/mm-media/examples/convert.rs):

```sh
cargo run -p mm-media --example convert -- input.mp3 output.flac 48000
```

## Develop

```sh
nix develop      # or `direnv allow`
just check       # formatting, lints, tests, WebAssembly, TypeScript and licences
```

See [CONTRIBUTING.md](CONTRIBUTING.md), including setup without Nix. Libraries
here never depend on an application that uses them.

## License

[MPL-2.0](LICENSE).
