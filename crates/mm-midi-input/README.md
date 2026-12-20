# mm-midi-input

MIDI device input: list the ports, open one, and receive each message with the
time it arrived, decoded into [`mm-midi`](../mm-midi/README.md)'s
`MidiMessage`.

`Devices` talks to the system (ALSA sequencer ports on Linux) through
[`midir`](https://crates.io/crates/midir). `MockInputs` is a source made in
memory for tests and demos, with no hardware:

```rust
use mm_midi_input::{MidiInputs, MockInputs};

let keys = MockInputs::new(["Keys"]);
let (tx, rx) = std::sync::mpsc::channel();
let open = keys
    .connect("Keys", Box::new(move |received| tx.send(received.msg).unwrap()))
    .unwrap();
keys.send("Keys", &[0x90, 60, 100]);
assert!(rx.try_recv().is_ok());
drop(open); // closes the port
```

The handler runs on the MIDI backend's thread. To play an instrument with no
allocation or locking on the audio thread, push the message into the queue from
`MidiNode::take_live_sender`.

## Clock, timecode and output

`connect_raw` hands over every message a port sends, as bytes;
`mm_midi::sync::SyncMessage` reads the clock and timecode ones. `MidiOutputs`
is the other direction: `OutputDevices` for the system's ports and
`MockOutputs`, which records what is sent.

## Features

- `devices` (default): `Devices`. Turn it off to build without ALSA or any
  MIDI backend. On `wasm32` it is left out either way.

## Limits

- Channel messages only: aftertouch, clock, system and sysex are dropped.
- Arrival times are taken when the message reaches this process.
- Real ports have not been exercised by the tests, which use `MockInputs`.
