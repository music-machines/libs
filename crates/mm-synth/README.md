# mm-synth

Two instruments for [`mm-midi`](../mm-midi/README.md): a polyphonic subtractive
synthesizer and a sampler. Both allocate their voices up front, so playing never
allocates, and both build for `wasm32-unknown-unknown`.

## Render a MIDI file to WAV

```sh
cargo run -p mm-synth --example play_midi -- crates/mm-synth/examples/demo.mid out.wav
```

`demo.mid` is a C major scale followed by a held chord at 120 bpm. The command
writes a 5.5 s, 48 kHz stereo, 32-bit float WAV and prints its length, event
count and peak. Add `--wave sine|saw|square|triangle` or `--rate 44100`. No
audio device is used.

## Use in a graph

```rust
use mm_graph::GraphBuilder;
use mm_midi::{offline, MidiClip, MidiNode, TempoMap};
use mm_synth::{Synth, SynthParams};

fn main() {
    let mut clip = MidiClip::new(480);
    clip.note(0, 960, 0, 69, 100); // A4 for two beats
    let events = clip.schedule(&TempoMap::constant(480, 120.0), 48_000, 0);

    let mut graph = GraphBuilder::new();
    let synth = graph.add(MidiNode::new(Synth::new(SynthParams::default(), 48_000), events));
    let mut graph = graph.compile(synth, 512).unwrap();

    let audio = offline::render(&mut graph, 48_000, 0, 48_000, 512).unwrap();
    assert!(audio.l.iter().any(|&s| s.abs() > 0.05));
}
```

For live playing, call `take_live_sender()` on the `MidiNode` before adding it
to the graph and push messages into the queue.

## Synth

Two oscillators (sine, PolyBLEP saw and square, triangle) into a resonant
low-pass filter with its own ADSR, key tracking and an amplitude ADSR.
`SynthParams` sets all of it, including the voice count (16 by default).
Output is a plain sum, so lower `gain` for large chords; nothing limits or
clips it.

## Sampler

Zones map samples to key and velocity ranges, may loop between two points, and
zones with a `round_robin` number take turns on a key. A long sample can keep
only its start in memory and read the rest from a `SampleSource`
(`Zone::streamed`); the sampler then says where its voices are through a
`VoiceFeed`, which `mm_media::VoiceStreams` uses to read ahead.

```rust
use std::sync::Arc;
use mm_core::AudioClip;
use mm_synth::{Sampler, SamplerParams, Zone};

fn build(piano_c4: Arc<AudioClip>, kick: Arc<AudioClip>) -> Sampler {
    let mut drum = Zone::new(kick, 36).keys(36, 36);
    drum.one_shot = true;
    let piano = Zone::new(piano_c4, 60).keys(48, 84);
    Sampler::new(vec![drum, piano], SamplerParams::default(), 48_000)
}
```

A `Zone` maps a clip (for example from `mm_media::load`) to a key and velocity
range with a root key, fine tuning, gain, pan, an optional sustain loop and a
one-shot flag. The first matching zone plays. Pitch changes use linear
interpolation, and differences between the sample's rate and the output rate
are compensated.

## SoundFont

`SoundFont::load` reads an `.sf2` file into memory once; cloning it shares the
samples. `SoundFontSynth::new` is a General MIDI synth (16 channels, program
changes, drums on channel 10) and `SoundFontSynth::with_preset` is one sound of
it. Synthesis is [`rustysynth`](https://crates.io/crates/rustysynth), which
allocates nothing while playing. SF3 (compressed) files are not supported. No
SoundFont is included: the tests generate a tiny one (`mm_testing::sf2`).

```rust,no_run
use mm_synth::{SoundFont, SoundFontParams, SoundFontSynth};

let font = SoundFont::load(std::path::Path::new("GeneralUser-GS.sf2"))?;
let piano = SoundFontSynth::with_preset(&font, 48_000, &SoundFontParams::default(), 0, 0)?;
# let _ = piano;
# Ok::<(), mm_synth::SoundFontError>(())
```

## Every instrument

- Pitch bend (range set in the parameters), CC 1 mod wheel (vibrato, half a
  semitone at most), CC 7 volume, CC 10 pan, CC 64
  sustain pedal, CC 120 all sound off, CC 123 all notes off. Velocity scales the
  level linearly.
- Voice stealing: the same key on the same channel reuses its voice; otherwise
  an idle voice, then the quietest releasing voice, then the oldest.
- Output does not depend on the block size.

## Limits

- One sound per instrument: program changes and the General MIDI drum channel
  are not interpreted.
- Stealing has no separate fade-out, so a stolen voice can click slightly.
- Linear interpolation and the sampler's lack of anti-alias filtering are
  audible when transposing far up.
- The tests check pitch, timing and levels by analysing rendered samples.
  Nobody has judged the sound by ear.
