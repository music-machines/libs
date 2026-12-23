use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// A plugin found in a `.clap` file, an `.lv2` bundle or a `.vst3` bundle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginDescriptor {
    /// The CLAP id, the LV2 URI, or the VST3 class id in hexadecimal.
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub version: String,
    pub description: String,
    /// CLAP feature strings such as `instrument` or `audio-effect`.
    pub features: Vec<String>,
}

impl PluginDescriptor {
    pub fn is_instrument(&self) -> bool {
        self.features.iter().any(|f| f == "instrument")
    }

    /// Whether it says it works on notes rather than on audio.
    pub fn is_note_effect(&self) -> bool {
        self.features.iter().any(|f| f == "note-effect")
    }
}

/// The result of scanning several files.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ScanReport {
    pub plugins: Vec<ScannedPlugin>,
    /// Files that failed, crashed or hung while being scanned, with why.
    pub failures: Vec<(PathBuf, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScannedPlugin {
    pub path: PathBuf,
    pub descriptor: PluginDescriptor,
}

/// Most audio output ports beyond the main one that are carried.
pub const MAX_AUX_OUTPUTS: usize = 31;

/// An audio output port beyond the main one, as of a multi-output instrument.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputPort {
    pub name: String,
    /// Read as stereo: a mono port is heard on both sides.
    pub channels: u32,
}

/// What a loaded plugin offers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginInfo {
    pub name: String,
    /// Channels of the main audio input, 0 if it has none.
    pub audio_inputs: u32,
    /// Channels of the main audio output, 0 if it has none.
    pub audio_outputs: u32,
    /// Channels of the sidechain input (the second audio input port), 0 if it
    /// has none.
    #[serde(default)]
    pub sidechain_inputs: u32,
    pub note_input: bool,
    /// Whether it sends notes or other MIDI out.
    #[serde(default)]
    pub note_output: bool,
    /// The output ports after the main one, at most [`MAX_AUX_OUTPUTS`].
    #[serde(default)]
    pub aux_outputs: Vec<OutputPort>,
    /// Frames of latency the plugin itself reports. `PluginProcessor::latency`
    /// adds what the process boundary costs.
    pub latency: u32,
    /// Frames the plugin says it keeps sounding after its input stops, when it
    /// was loaded. `u32::MAX` means for ever.
    pub tail: u32,
    pub has_state: bool,
    /// It has a window of its own that can be embedded in an X11 window; see
    /// [`Plugin::open_gui`](crate::Plugin::open_gui).
    #[serde(default)]
    pub gui: bool,
}

/// The size of a plugin's window, in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuiSize {
    pub width: u32,
    pub height: u32,
    /// Whether the plugin lets its window be given another size.
    pub resizable: bool,
}

/// What a plugin's window has done since last asked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuiState {
    pub open: bool,
    /// The size the plugin now wants its window to be.
    pub resize: Option<GuiSize>,
    /// The plugin closed it itself.
    pub closed: bool,
}

/// One plugin parameter and its current value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ParamInfo {
    pub id: u32,
    pub name: String,
    /// `/`-separated group path, empty at the top level.
    pub module: String,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    pub value: f64,
    /// The plugin's own text for `value`, such as `-6.0 dB`.
    pub text: String,
    pub stepped: bool,
    pub hidden: bool,
    pub readonly: bool,
    pub automatable: bool,
}

/// An event for a plugin, delivered at an exact frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PluginEvent {
    NoteOn {
        channel: u8,
        key: u8,
        velocity: u8,
    },
    NoteOff {
        channel: u8,
        key: u8,
        velocity: u8,
    },
    /// Any other channel message, such as a controller or pitch bend. Dropped if
    /// the plugin does not take raw MIDI.
    Midi([u8; 3]),
    Param {
        id: u32,
        value: f64,
    },
    AllNotesOff,
    /// The first of the three events [`Transport`] travels as; see
    /// [`crate::PluginProcessor::push_transport`].
    Tempo {
        bpm: f64,
        playing: bool,
        numerator: u8,
        denominator: u8,
    },
    /// The song position in quarter notes.
    Beats(f64),
    /// The bar the position is in: its number from 0, and where it starts in
    /// quarter notes. Comes between [`Self::Beats`] and [`Self::Seconds`].
    Bar {
        number: i32,
        start: f64,
    },
    /// The song position in seconds; the last of the three.
    Seconds(f64),
}

/// Where the song is, for plugins that keep time with it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transport {
    pub playing: bool,
    /// Quarter notes a minute.
    pub tempo: f64,
    /// The position in quarter notes, negative before the song's start.
    pub beats: f64,
    pub seconds: f64,
    /// The time signature.
    pub numerator: u8,
    pub denominator: u8,
    /// The bar the position is in, for a song whose time signature changes.
    /// `None` counts bars of this signature from the start of the song.
    pub bar: Option<Bar>,
}

/// A bar of the song.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bar {
    /// From 0.
    pub number: i32,
    /// Where it starts, in quarter notes.
    pub start: f64,
}

/// Whether the host process behind a plugin is usable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    Running,
    /// The process exited on its own, usually a crash in the plugin.
    Crashed,
    /// The process stopped responding and was killed.
    Hung,
    /// Shut down on request.
    Stopped,
}
