# mm-plugin

Hosts [CLAP](https://cleveraudio.org), [LV2](https://lv2plug.in) and
[VST3](https://steinbergmedia.github.io/vst3_dev_portal/) plugins in a separate
process. The engine never loads plugin code: audio and events cross through shared memory, and if the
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

`scan_files` reads what each `.clap` file or `.lv2` or `.vst3` bundle contains, one process
each, so a plugin that crashes or hangs while loading is reported and skipped.
`default_search_paths` covers `$CLAP_PATH`, `~/.clap`, `$LV2_PATH` or `~/.lv2`,
`$VST3_PATH`, `~/.vst3`, and the system folders.

`Plugin::load` takes the file or bundle and the plugin's id: a CLAP id, an LV2
URI or a VST3 class id in hexadecimal. Everything else is the same for all three.

VST3 parameters are normalised: a continuous one runs from 0 to 1, a stepped one
counts its steps. MIDI controllers, channel pressure and pitch bend reach a VST3
plugin as changes to the parameters it maps them to.

To check installed plugins without an audio device or a window, run
`just plugin-check` (or `just plugin-check path/to/folder`). Each one is loaded, has
parameters set and read back, is played, and has its state restored into a second
instance; `--only TEXT` narrows it by name or id.

## Extra outputs and MIDI out

`PluginInfo::aux_outputs` names each output port after the main one, up to
`MAX_AUX_OUTPUTS`. After `PluginProcessor::process`, `read_output` gives one of
them for the same frames, on the same delay as the main output.
`PluginInfo::note_output` says the plugin sends MIDI, which `take_midi` hands
over with each message's frame: a CLAP note port or MIDI events, an LV2 atom
output that takes MIDI, or a VST3 event bus. A plugin with notes in and out and
no audio at all is loaded like any other.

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

## Windows

A plugin's own window can be shown inside an X11 window of yours (on Wayland,
one of an XWayland client). The plugin still runs in its process and draws there.

```rust,ignore
if plugin.info().gui {
    let size = plugin.open_gui(x11_window_id)?; // make your window this large
    // Every few tens of milliseconds:
    let state = plugin.poll_gui()?;
    // `state.resize`: the plugin wants another size. `state.closed`: it shut.
    // `resize_gui` when the user resizes (`size.resizable`), then `close_gui`.
}
```

What the window changes reaches the sound and `params` at once. Ask for `params`
and `save_state` to keep it.

| Format | Window | What the host offers it |
|---|---|---|
| CLAP | `clap.gui`, embedded X11 | `gui`, `timer-support`, `posix-fd-support`, `params` flush |
| VST3 | `IPlugView`, `X11EmbedWindowID` | `IPlugFrame`, `IRunLoop` |
| LV2 | `ui:X11UI` | `ui:parent`, `ui:resize`, `ui:idleInterface`, `urid`, `options`, `log` |

- `gui` in `PluginInfo` is exact for CLAP and LV2. VST3 only tells by making the
  view, so there it means the plugin has a controller, and `open_gui` may refuse.
- Gtk and Qt LV2 UIs are not shown, and floating CLAP windows are not used.
- An LV2 UI speaks to its plugin through control ports only: no `instance-access`,
  `data-access` or atom messages, so choosing files in one does nothing.
- The tests use windows that draw nothing, given a made-up parent id. That a real
  plugin's window appears, paints, takes input and resizes in yours can only be
  checked by eye on a desktop.

## LV2

No system library is needed: the host reads a bundle's Turtle files itself and
loads the plugin.

- Offered to plugins: `urid:map` and `unmap`, `options` with the block length and
  sample rate, `bufsz:boundedBlockLength`, `work:schedule`, `log`, and
  `state:mapPath` and `freePath`. A plugin requiring anything else is refused
  with the feature's name.
- Parameters are the control input ports. A port's id is a hash of its symbol.
  A block is run in pieces so that each change lands on its frame.
- The state holds the control ports and the plugin's `state` properties.
- Latency comes from the port that reports it, and follows it while running.
- A sidechain is an input marked `lv2:isSideChain` or in a sidechain port group.
- Offline, the worker's jobs finish before the next block, so renders repeat.
- Allowances for plugins as published: Turtle is read leniently, plugins are
  given zeroed memory (on glibc) as some never clear theirs, and Qt-based ones
  are told to draw nowhere when there is no window to draw in.
- Not supported: presets, `patch:` parameters (such as file paths), old event
  ports, default state, and tails (LV2 does not say).

## Limits

- Linux is the only system tested. It builds on other Unixes, with polling in
  place of futexes, and only its data types exist elsewhere.
- Plugin windows need X11. Parameter changes a plugin makes itself are seen the
  next time you ask for `params`.
- No loop points or recording state in the transport, and no modulation or note
  expression.
- Audio is stereo on each port: a mono input gets the average. A CLAP plugin's
  second input port is its sidechain and further inputs get silence. LV2 has no
  output ports to speak of, so audio outputs after the first two are paired in
  order.
- Only notes and plain MIDI messages come out: no SysEx, note expression or
  parameter changes.
- The host asks for `SCHED_FIFO` and carries on without it if refused, which can
  show up as late blocks on a busy system. See `PluginProcessor::late_blocks`.
- Restarts are at most one every 50 ms.
- No host `thread-pool`.
