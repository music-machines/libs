//! A hosted plugin as a render graph node or a MIDI instrument.

use mm_graph::{Buf, Node};
use mm_midi::{Instrument, MidiMessage};

use crate::client::PluginProcessor;
use crate::types::PluginEvent;

/// An effect insert.
pub struct PluginEffect(pub PluginProcessor);

impl Node for PluginEffect {
    fn process(&mut self, input: &Buf, out: &mut Buf, frames: usize) {
        self.0.process(
            &input.l[..frames],
            &input.r[..frames],
            &mut out.l[..frames],
            &mut out.r[..frames],
        );
    }

    fn process_keyed(&mut self, _: u64, input: &Buf, key: &Buf, out: &mut Buf, frames: usize) {
        self.0.process_keyed(
            &input.l[..frames],
            &input.r[..frames],
            &key.l[..frames],
            &key.r[..frames],
            &mut out.l[..frames],
            &mut out.r[..frames],
        );
    }

    fn latency(&self) -> usize {
        self.0.latency()
    }
}

/// An instrument, for [`mm_midi::MidiNode`].
pub struct PluginInstrument {
    processor: PluginProcessor,
    silence: Vec<f32>,
    l: Vec<f32>,
    r: Vec<f32>,
}

impl PluginInstrument {
    /// `max_block` is the graph's largest block.
    pub fn new(processor: PluginProcessor, max_block: usize) -> Self {
        let block = vec![0.0; max_block.max(1)];
        Self {
            processor,
            silence: block.clone(),
            l: block.clone(),
            r: block,
        }
    }
}

impl Instrument for PluginInstrument {
    fn event(&mut self, msg: MidiMessage) {
        let event = match msg {
            MidiMessage::NoteOn {
                channel,
                key,
                velocity,
            } if velocity > 0 => PluginEvent::NoteOn {
                channel,
                key,
                velocity,
            },
            MidiMessage::NoteOn {
                channel,
                key,
                velocity,
            }
            | MidiMessage::NoteOff {
                channel,
                key,
                velocity,
            } => PluginEvent::NoteOff {
                channel,
                key,
                velocity,
            },
            MidiMessage::ControlChange {
                channel,
                controller,
                value,
            } => PluginEvent::Midi([0xb0 | channel, controller, value]),
            MidiMessage::ProgramChange { channel, program } => {
                PluginEvent::Midi([0xc0 | channel, program, 0])
            }
            MidiMessage::PitchBend { channel, value } => {
                let v = (i32::from(value) + 8192).clamp(0, 16383) as u16;
                PluginEvent::Midi([0xe0 | channel, (v & 0x7f) as u8, (v >> 7) as u8])
            }
            MidiMessage::ChannelPressure { channel, value } => {
                PluginEvent::Midi([0xd0 | channel, value, 0])
            }
            MidiMessage::PolyPressure {
                channel,
                key,
                value,
            } => PluginEvent::Midi([0xa0 | channel, key, value]),
        };
        self.processor.push_event(0, event);
    }

    fn render(&mut self, l: &mut [f32], r: &mut [f32]) {
        let mut at = 0;
        while at < l.len() {
            let n = self.l.len().min(l.len() - at);
            self.processor.process(
                &self.silence[..n],
                &self.silence[..n],
                &mut self.l[..n],
                &mut self.r[..n],
            );
            for i in 0..n {
                l[at + i] += self.l[i];
                r[at + i] += self.r[i];
            }
            at += n;
        }
    }

    fn latency(&self) -> usize {
        self.processor.latency()
    }

    fn all_notes_off(&mut self) {
        self.processor.push_event(0, PluginEvent::AllNotesOff);
    }
}
