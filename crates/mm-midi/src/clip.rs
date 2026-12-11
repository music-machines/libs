use crate::event::{Event, MidiMessage};
use crate::tempo::TempoMap;

/// A message at a frame on the render timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameEvent {
    pub frame: u64,
    pub msg: MidiMessage,
}

/// A sequence of MIDI events at a resolution of `ppq` ticks per quarter note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MidiClip {
    pub ppq: u32,
    events: Vec<Event>,
    /// Length of the clip in ticks (at least the last event).
    pub length_ticks: u64,
}

impl MidiClip {
    pub fn new(ppq: u32) -> Self {
        Self {
            ppq,
            events: Vec::new(),
            length_ticks: 0,
        }
    }

    /// Events in time order.
    pub fn events(&self) -> &[Event] {
        &self.events
    }

    /// Add an event, keeping the list sorted (later pushes at the same tick
    /// come after earlier ones).
    pub fn push(&mut self, tick: u64, msg: MidiMessage) {
        let at = self.events.partition_point(|e| e.tick <= tick);
        self.events.insert(at, Event { tick, msg });
        self.length_ticks = self.length_ticks.max(tick);
    }

    /// Append an event known to be at or after the last one.
    pub(crate) fn push_sorted(&mut self, tick: u64, msg: MidiMessage) {
        self.events.push(Event { tick, msg });
        self.length_ticks = self.length_ticks.max(tick);
    }

    /// A note: on at `tick`, off `length` ticks later.
    pub fn note(&mut self, tick: u64, length: u64, channel: u8, key: u8, velocity: u8) {
        self.push(
            tick,
            MidiMessage::NoteOn {
                channel,
                key,
                velocity,
            },
        );
        self.push(
            tick + length,
            MidiMessage::NoteOff {
                channel,
                key,
                velocity: 0,
            },
        );
    }

    /// Convert to frame positions for the scheduler: `start_frame` is where
    /// tick 0 of the clip lands on the timeline. Note-offs come before other
    /// messages and note-ons at the same frame, so a repeated note retriggers.
    pub fn schedule(
        &self,
        tempo: &TempoMap,
        sample_rate: u32,
        start_frame: u64,
    ) -> Vec<FrameEvent> {
        let rescale = |t: u64| {
            if self.ppq == tempo.ppq() {
                t
            } else {
                (t as u128 * tempo.ppq() as u128 / self.ppq.max(1) as u128) as u64
            }
        };
        let mut out: Vec<FrameEvent> = self
            .events
            .iter()
            .map(|e| FrameEvent {
                frame: start_frame + tempo.tick_to_frame(rescale(e.tick), sample_rate),
                msg: e.msg.normalized(),
            })
            .collect();
        let rank = |m: &MidiMessage| match m {
            MidiMessage::NoteOff { .. } => 0,
            MidiMessage::NoteOn { .. } => 2,
            _ => 1,
        };
        out.sort_by_key(|e| (e.frame, rank(&e.msg)));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_keeps_order_and_length() {
        let mut c = MidiClip::new(480);
        c.note(480, 240, 0, 60, 100);
        c.note(0, 480, 0, 64, 100);
        let ticks: Vec<u64> = c.events().iter().map(|e| e.tick).collect();
        assert_eq!(ticks, [0, 480, 480, 720]);
        assert_eq!(c.length_ticks, 720);
    }

    #[test]
    fn schedule_converts_and_orders_offs_first() {
        let mut c = MidiClip::new(480);
        c.note(0, 480, 0, 60, 100);
        c.note(480, 480, 0, 60, 100); // retrigger on the frame the first ends
        let t = TempoMap::constant(480, 120.0);
        let ev = c.schedule(&t, 48_000, 1_000);
        let frames: Vec<u64> = ev.iter().map(|e| e.frame).collect();
        assert_eq!(frames, [1_000, 25_000, 25_000, 49_000]);
        assert!(matches!(ev[1].msg, MidiMessage::NoteOff { .. }));
        assert!(matches!(ev[2].msg, MidiMessage::NoteOn { .. }));
    }

    #[test]
    fn schedule_rescales_other_resolutions() {
        let mut c = MidiClip::new(96);
        c.push(
            96,
            MidiMessage::ProgramChange {
                channel: 0,
                program: 1,
            },
        );
        let t = TempoMap::constant(480, 120.0);
        assert_eq!(c.schedule(&t, 48_000, 0)[0].frame, 24_000);
    }
}
