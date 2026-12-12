# @mm/audio-settings

The audio and MIDI settings form `cut` and `daw` share: output and input device,
sample rate, buffer size and, where there is MIDI, the MIDI input, followed by
what is actually running.

`<AudioSettingsForm state onChange />` draws it with plain elements under the
`mm-audio-settings` class; each application styles it and puts it in its own
dialog. `state` is what `mm-engine`'s `AudioState` serialises to. The engine
side (saving the choice, falling back when a device is gone, and noticing that
it has gone) is `mm_engine::{settings, backend}`.
