# mm-midi

MIDI for the render graph: events and clips, tempo-aware timing, Standard MIDI
File import and export, and a scheduler that delivers every event at its exact
frame. Instruments (see [`mm-synth`](../mm-synth/README.md)) plug in through the
`Instrument` trait. No audio device is needed and everything builds for
`wasm32-unknown-unknown`.

```rust
use mm_graph::GraphBuilder;
use mm_midi::{offline, Instrument, MidiClip, MidiMessage, MidiNode, TempoMap};

/// A trivial instrument: a click on every note-on.
struct Click(Vec<f32>);
impl Instrument for Click {
    fn event(&mut self, msg: MidiMessage) {
        if let MidiMessage::NoteOn { .. } = msg { self.0.push(1.0); }
    }
    fn render(&mut self, l: &mut [f32], r: &mut [f32]) {
        if let Some(c) = self.0.pop() { l[0] += c; r[0] += c; }
    }
    fn all_notes_off(&mut self) {}
}

fn main() {
    let mut clip = MidiClip::new(480);
    clip.note(0, 480, 0, 60, 100);
    clip.note(480, 480, 0, 62, 100);
    let tempo = TempoMap::constant(480, 120.0);
    let events = clip.schedule(&tempo, 48_000, 0);

    let mut graph = GraphBuilder::new();
    let node = graph.add(MidiNode::new(Click(Vec::new()), events));
    let mut graph = graph.compile(node, 512).unwrap();

    let audio = offline::render(&mut graph, 48_000, 0, 48_000, 100).unwrap();
    assert_eq!(audio.l[0], 1.0);      // first note, frame 0
    assert_eq!(audio.l[24_000], 1.0); // second note, half a second later
}
```

## Parts

- **`MidiMessage` / `Event`**: note on and off, control change, program change
  and pitch bend, on channels 0 to 15. A note-on with velocity 0 is turned into
  a note-off when a file is read or a clip scheduled. `from_bytes` decodes a
  message from a device (see [`mm-midi-input`](../mm-midi-input/README.md)).
- **`MidiClip`**: events sorted by tick at a resolution of `ppq` ticks per
  quarter note. `note(tick, length, channel, key, velocity)` adds a pair.
- **`TempoMap`**: tempo changes. `tick_to_frame` and `frame_to_tick` use exact
  integer arithmetic from the start of the piece, so a long piece never drifts.
  Ticks are converted to the nearest frame.
- **`Smf`**: `Smf::parse(bytes)` reads format 0, 1 and 2 files (tracks are merged
  by time) with running status, tempo changes and velocity-0 note-offs. SMPTE
  time division is rejected. Malformed or truncated input returns an error and
  cannot allocate more than a fixed number of events. `to_bytes()` writes a
  single-track format 0 file.
- **`MidiClip::schedule(&tempo, sample_rate, start_frame)`** converts to frame
  positions. At the same frame, note-offs run before other messages and
  note-ons, so a repeated note retriggers.
- **`MidiNode`**: the graph node. It splits each block at event frames and calls
  the instrument in between, so timing is sample accurate whatever the block
  size, and a render in blocks of 1 equals one in blocks of 512. It follows the
  graph's `process_at` position: after a seek or a loop wrap it releases
  sounding notes and re-sends the latest controller, pitch-bend and program
  values from before the new position. `take_live_sender()` returns a lock-free
  queue for live playing (applied at the start of the next block).
- **`offline::render`** runs a compiled graph in blocks and returns an
  `AudioClip`.

## Limits

- Notes already sounding when playback starts in the middle of a piece are not
  restarted.
- Aftertouch, system messages, sysex and meta events other than tempo are
  ignored when reading files. Time signatures and track names are dropped.
- There is one clip per `MidiNode`; use several nodes for several tracks.
