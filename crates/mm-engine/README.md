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

## Limits

- Output only. There is no recording yet.
- The device must offer `f32` samples.
- Only Linux has been used for development, with the ALSA and JACK hosts
  available.
- Automated tests drive the processing code without opening a device.
