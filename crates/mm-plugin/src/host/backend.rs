//! What a plugin format gives the host: an instance for the main thread and a
//! processor for the audio thread.

use std::sync::Arc;

use anyhow::{bail, Result};

use crate::types::{GuiSize, ParamInfo, PluginInfo, Transport};

/// A loaded plugin, as the main thread uses it.
pub(crate) trait Instance: Send + Sync {
    fn info(&self) -> PluginInfo;
    fn params(&self) -> Vec<ParamInfo>;
    /// A parameter is about to be changed on the audio thread.
    fn param_set(&self, _id: u32, _value: f64) {}
    fn save_state(&self) -> Result<Vec<u8>>;
    fn load_state(&self, data: &[u8]) -> Result<()>;
    /// Whether [`Self::load_state`] must not run while the plugin processes.
    fn restores_while_stopped(&self) -> bool {
        false
    }
    fn latency(&self) -> u32;
    /// Frames of tail; `u32::MAX` for one that never ends.
    fn tail(&self) -> u32 {
        0
    }
    fn run_main_thread_callback(&self) {}
    /// Whether the plugin has asked for a restart since the last call.
    fn take_restart_request(&self) -> bool {
        false
    }
    /// Restart the plugin. The caller has stopped processing.
    fn reactivate(&self) -> Result<()> {
        Ok(())
    }
    /// Whether the latency or tail has changed since the last call.
    fn take_timing_change(&self) -> bool;
    /// Put the plugin's window inside the X11 window `parent` and show it.
    /// All the window calls are on the main thread.
    fn gui_open(&self, _parent: u64) -> Result<GuiSize> {
        bail!("this plugin has no window")
    }
    /// The parent has been resized; returns the size the plugin took.
    fn gui_resize(&self, _width: u32, _height: u32) -> Result<GuiSize> {
        bail!("this plugin's window cannot be resized")
    }
    fn gui_close(&self) {}
    /// Called every few milliseconds while the window is open, for the
    /// plugin's timers and file descriptors.
    fn gui_idle(&self) {}
    /// What the window has done since the last call.
    fn gui_events(&self) -> GuiEvents {
        GuiEvents::default()
    }
    /// The audio side. Called once, on the audio thread.
    fn processor(self: Arc<Self>, max_block: usize, sample_rate: f64) -> Box<dyn Processor>;
}

/// What a plugin's window has done.
#[derive(Default)]
pub(crate) struct GuiEvents {
    /// The size it wants its parent to be.
    pub resize: Option<GuiSize>,
    pub closed: bool,
    /// Parameters moved in the window that the audio side has yet to hear of.
    pub params: Vec<(u32, f64)>,
    /// The plugin wants its parameter events exchanged soon.
    pub flush: bool,
}

/// The audio side of a plugin, used by one thread. Events are queued for the
/// next [`Self::run`] in order of their frame.
pub(crate) trait Processor {
    /// Get ready to run. False if the plugin refuses.
    fn start(&mut self) -> bool;
    fn stop(&mut self);
    /// Forget everything the plugin has heard.
    fn reset(&mut self);
    /// Drop the events of the last block.
    fn begin(&mut self);
    fn param(&mut self, time: u32, id: u32, value: f64);
    fn note(&mut self, time: u32, on: bool, channel: u8, key: u8, velocity: u8);
    fn midi(&mut self, time: u32, data: [u8; 3]);
    fn transport(&mut self, time: u32, at: Transport);
    /// The first `n` frames of input. Without a `key` the sidechain is silent.
    fn input(&mut self, l: &[f32], r: &[f32], key: Option<(&[f32], &[f32])>);
    /// Process `n` frames. `carried` is where the song is at the first of them,
    /// for a block in which nothing says so at frame 0.
    fn run(&mut self, n: usize, carried: Option<Transport>);
    /// The main output of the last run, as stereo.
    fn output(&mut self, l: &mut [f32], r: &mut [f32]);
    /// Apply the queued parameter changes while no audio is flowing.
    fn flush(&mut self);
    /// Output ports after the main one.
    fn aux_outputs(&self) -> usize {
        0
    }
    /// One of those, of the last run, as stereo.
    fn aux_output(&mut self, _port: usize, _l: &mut [f32], _r: &mut [f32]) {}
    /// The MIDI the last run sent out, each with its frame, in order.
    fn midi_out(&mut self, _f: &mut dyn FnMut(u32, [u8; 3])) {}
}
