# mm-engine

Plays an [`mm-graph`](../mm-graph/README.md) on the default output device through
cpal. It provides play, pause and seek, and lets you replace the graph during
playback without the audio thread allocating, freeing or waiting.

```rust,no_run
use mm_engine::{play_graph, Config};
use mm_graph::{GraphBuilder, SineSource};

fn tone(sample_rate: u32, frequency: f32) -> anyhow::Result<mm_graph::Compiled> {
    let mut graph = GraphBuilder::new();
    let source = graph.add(SineSource::new(frequency, sample_rate as f32, 0.1));
    Ok(graph.compile(source, 1024)?)
}

fn main() -> anyhow::Result<()> {
    let mut player = play_graph(&Config::new(), |rate| tone(rate, 440.0))?;
    let sample_rate = player.info.sample_rate;
    std::thread::sleep(std::time::Duration::from_secs(1));

    // Swap in a new graph while playing.
    player.graph.publish(tone(sample_rate, 660.0)?);
    std::thread::sleep(std::time::Duration::from_secs(1));

    player.transport.pause();
    Ok(())
}
```

Sound plays while the returned `LivePlayer` is alive. Call
`player.graph.collect()` now and then to free replaced graphs; `publish` also
does this.

## Playing instruments live

The graph above is silent while paused. `player.graph.publish_monitor(graph)`
installs a second one that runs in every callback, playing or not, and is added
to the output: put an instrument there with no scheduled events and feed it
through `MidiNode::take_live_sender`. `Transport::position_at(instant, rate)`
says which frame was being heard when a key was pressed, for recording it.

## Count-in

`Transport::count_in(beats, frames_per_beat, beats_per_bar)` makes the next
playback click that many beats before the playhead moves. A recorder attached to
the same transport waits until the count-in is over.

## Sample rate

By default a device runs at its default rate, which `DeviceInfo::sample_rate`
reports and `play_graph` passes to your `make` closure so media can be
resampled to match. To open a project at another rate, set
`Config::sample_rate` (output) or `InputOptions::sample_rate` (input) to a rate
the device supports. A device that cannot run at it makes the open call fail
with an error naming the common rates it does accept, rather than silently
using another one. `output_sample_rates(host)` and
`input_sample_rates(host, device)` return the supported spans per channel count
(`f32` formats only), and `common_rates(&ranges)` reduces them to the usual
rates such as 44.1, 48 and 96 kHz. Recording follows the input rate, so use the
same rate on both sides if you monitor. Drivers can still reject a rate that
they advertise. Choosing and reporting rates is unit-tested; applying a rate to
real hardware is not.

## Looping

`Transport::set_loop(start, end)` loops the frames `start..end` (the end is
excluded) while playing, and `clear_loop()` turns it off. The wrap is sample
accurate and gapless: the audio thread ends each render at the loop end and
continues at `start` inside the same callback, so the result is the same for
every callback size, including loops shorter than one block. Nodes receive the
wrapped timeline position through `process_at`, so clip players loop with no
extra work. Changing the loop while playing takes effect at the next callback and
never allocates or waits. A playhead already past the loop end plays on without
wrapping. Stateful nodes such as oscillators or filters are not reset at the
wrap; only position-driven nodes (clip players) loop seamlessly by themselves.

## Varispeed, winding and scrubbing

`Transport::set_speed` plays the timeline at a quarter to four times its speed,
pitch and all, by rendering it at that rate and reading the result with cubic
interpolation; 1 leaves it untouched. `set_shuttle(rate)` winds the playhead, up
to eight times either way, and `set_scrub(Some(frame))` drags it towards a
frame. Both sound 40 ms snippets of what passes, at no more than twice speed,
playing or not. The graph renders in short runs from changing places while
winding, so nodes that carry state from block to block may be rough there.
`position_at` is only approximate at another speed; don't record then.

## Recording

`open_input` opens an input device and returns a `Recorder` you control from
any thread. Takes are written to disk by a separate thread, so the audio
callback never allocates, locks, blocks or does I/O.

```rust,no_run
use mm_engine::{list_input_devices, open_input, InputOptions, RecorderConfig, StartAt};

fn main() -> anyhow::Result<()> {
    for d in list_input_devices() {
        println!("{}: {} ({} ch)", d.host, d.name, d.channels);
    }

    let mut cfg = RecorderConfig::new("takes");
    cfg.monitor = false;
    let mut input = open_input(&InputOptions::default(), cfg)?;

    input.recorder.start(StartAt::Now)?;
    std::thread::sleep(std::time::Duration::from_secs(5));
    let take = input.recorder.stop()?;

    println!("{} frames at {} Hz in {}", take.frames, take.sample_rate, take.path.display());
    println!("dropped: {}", take.dropped_frames);
    Ok(())
}
```

- **Devices.** `list_input_devices()` lists every host's input devices.
  `InputOptions` selects a host and a device by name (default device if unset).
  The device's own sample rate is used.
- **Start and stop.** `Recorder::start(StartAt::Now)` begins at the next input
  callback. `StartAt::Frame(n)` punches in on the exact frame where the timeline
  reaches `n`, trimming the first block if needed. The timeline is the position
  of a `live::Transport` set in `RecorderConfig::transport`, or else the number
  of input frames since the stream opened. `Take::start_frame` is where the
  first recorded frame landed on that timeline. The punch-in is exact against
  the timeline you give it. Input and output run on separate callbacks, so how
  closely a transport position matches what you hear depends on device latency,
  which is not compensated for.
  `stop()` waits for the audio thread to acknowledge and for the file to be
  complete. The input callback has to keep running for that to happen.
- **Output.** Each take is a 32-bit float WAV. If `RecorderConfig::store` holds
  an `mm_media::AssetStore`, the file moves into the store, so `Take::asset` is
  its `AssetId` and `Take::path` points at the stored file. Identical audio is
  stored once.
- **Mono and stereo.** Takes are mono or stereo. By default a one-channel device
  records mono and any other device records its first two channels. Set
  `RecorderConfig::channels` to `Mono(n)` to take one channel of an interface,
  or `Stereo(l, r)` for any pair. `Stereo(0, 0)` duplicates a mono microphone
  onto both sides. Other channel counts are not supported.
- **Monitoring.** `Recorder::set_monitor(true/false)` switches input monitoring
  at any time, with or without a take running. Monitoring feeds a `MonitorTap`
  (from `take_monitor_tap()`) that you mix into your own output callback with
  `mix_into`, or play with `play_monitor`. The output device must run at the
  input's sample rate, because nothing resamples. There is no latency
  compensation, so monitor through a small buffer.
- **Overruns.** If the writer cannot keep up and the ring buffer fills, the
  callback drops that block and counts it. The file keeps its length and timing,
  with silence in place of the lost frames. `Take::dropped_frames` and
  `InputStats` (`dropped_frames`, `dropped_blocks`, `monitor_dropped_frames`,
  and `device_errors`, which includes xruns the device reports) show it. The ring
  holds `RecorderConfig::ring_seconds` (4 s by default). `InputStats::take_peak()`
  returns the peak level for a meter.

`Recorder::new(config, sample_rate, device_channels)` returns the recorder with
an `InputProcessor` whose `process(&[f32])` you call from any input source. The
tests and `cargo run -p mm-engine --example record -- --tone` use this to
record a generated tone without a device. Run the example with `--list`, or
`--device NAME --seconds 5 --monitor`, to use real hardware.

## Limits

- Playback and recording are separate streams. There is no duplex stream and no
  latency compensation.
- Devices must offer `f32` samples, for input and output.
- Only Linux has been used for development, with the ALSA and JACK hosts
  available.
- Automated tests drive the processing code without opening a device. Opening a
  real input device, device errors, and `play_monitor` have not been exercised
  by tests.

## Devices and settings

`system_devices` lists what there is. `AudioSettings` is the user's choice, saved
as JSON; `open_with_settings` opens it through a `Backend`, falling back to the
default device with a note when the chosen one is missing or busy. Poll
`LivePlayer::lost` and open again when a device disappears. `Mock` is a backend
whose devices a test can plug and unplug.

`Transport::position` is where the graph is rendering. Where the graph delays
audio to compensate for latency (see `mm-graph`), `heard_position` is what is
coming out of it, and `position_at` allows for it too.
