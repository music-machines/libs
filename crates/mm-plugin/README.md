# mm-plugin

Hosts [CLAP](https://cleveraudio.org) plugins in a separate process. The engine
never loads plugin code: audio and events cross through shared memory, and if the
plugin crashes or hangs, the engine keeps running and the plugin is bypassed.

```rust,no_run
use mm_plugin::{Config, HostCommand, Plugin, PluginEffect};

fn main() -> anyhow::Result<()> {
    let host = HostCommand::new("mm-plugin-host");
    let config = Config::realtime(48_000.0, 512);
    let plugin = Plugin::load(&host, "/usr/lib/clap/some.clap".as_ref(), "an.id", &config)?;

    for param in plugin.params()? {
        println!("{} = {}", param.name, param.text);
    }

    // A graph node; `PluginInstrument` is the same for `mm_midi::MidiNode`.
    let mut graph = mm_graph::GraphBuilder::new();
    let node = graph.add(PluginEffect(plugin.processor()));
    let _graph = graph.compile(node, 512)?;

    let saved = plugin.save_state()?; // store this with your project
    plugin.load_state(&saved)?;
    Ok(())
}
```

## The host process

Either build the `mm-plugin-host` binary (`--features host`), or enable the
`host` feature in your application and call `mm_plugin::host::run` from a
subcommand, then pass `HostCommand::new(current_exe).arg("that-subcommand")`.
Without the feature the engine side pulls in no plugin-loading code.

`scan_files` reads what each `.clap` file contains, one process per file, so a
plugin that crashes or hangs while loading is reported and skipped.
`default_search_paths` covers `$CLAP_PATH`, `~/.clap` and the system folders.

To check installed plugins without an audio device or a window, run
`just clap-check` (or `just clap-check path/to/folder`). Each one is loaded, has
parameters set and read back, is played, and has its state restored into a second
instance; `--only TEXT` narrows it by name or id.

## Latency and tail

Many plugins only learn their latency once they process. So at load the host
runs a block of silence through the plugin, honours a restart if it asks for one,
and resets it: `PluginInfo::latency` and `tail` are what will be heard. After
restoring state or parameters, call `Plugin::settle` once to do the same again.
While audio is running, a restart request deactivates and activates the plugin, and
`PluginProcessor::latency` and `tail` then give the new figures. Both are cheap
to read from the audio thread. During the restart a live stream gets the dry
signal for a moment.

## Transport

`PluginProcessor::push_transport` says where the song is at a frame of the next
block: playing or not, tempo, position and time signature. The plugin gets it as
CLAP's transport, and between calls the host runs the position on at that
tempo. Say it again at every tempo change and after a jump. A plugin never told
gets no transport and runs free.

## Realtime and offline

| | `Config::realtime` | `Config::offline` |
|---|---|---|
| Processing | never waits | waits for the host |
| Added latency | one block | none |
| Host too slow | that block is the dry signal | the render waits |

`Plugin::latency` is the total: the added latency plus what the plugin reports.
The nodes pass it to `mm-graph`, which delays parallel paths to match. In
realtime mode the latency must be at
least the size of the audio callback.

## Failures

`Plugin::status` reports `Crashed` when the host process dies and `Hung` when it
makes no progress for `hang_timeout`, or a control request outlasts
`request_timeout`; the process is then killed. The processor passes the dry signal
(delayed by the same latency), so an instrument goes silent. Load the plugin again
to recover, restoring the last state you saved.

## Sharing a processor

Clones of a `PluginProcessor` continue one stream, so you can rebuild a render
graph without restarting the plugin. Only one thread may process at a time.
Drop the last clone off the audio thread.

## Limits

- Linux is the only system tested. It builds on other Unixes, with polling in
  place of futexes, and only its data types exist elsewhere.
- No plugin windows. Parameter changes a plugin makes itself are seen the next
  time you ask for `params`.
- No loop points or recording state in the transport, and no modulation, note
  expression or sidechain inputs.
- Audio is stereo, on each plugin's first port: a mono port gets the average,
  and further ports (side chains, separate outputs) get silence or are ignored.
- The host asks for `SCHED_FIFO` and carries on without it if refused, which can
  show up as late blocks on a busy system. See `PluginProcessor::late_blocks`.
- Restarts are at most one every 50 ms.
- No host `timer-support`, `posix-fd-support` or `thread-pool`.
