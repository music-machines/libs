use mm_graph::{Buf, Node};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::clip::FrameEvent;
use crate::event::MidiMessage;

/// A sound source driven by MIDI. Implementations must not allocate, lock or
/// block in any method.
pub trait Instrument: Send {
    /// Handle one message, immediately.
    fn event(&mut self, msg: MidiMessage);

    /// Handle one message of the scheduled list, due at timeline `frame`, as
    /// against one played live. The same as [`event`](Self::event) unless an
    /// instrument needs to tell the two apart, say to silence what is
    /// scheduled while it plays something else.
    fn scheduled(&mut self, _frame: u64, msg: MidiMessage) {
        self.event(msg);
    }

    /// Add `l.len()` frames of output to `l` and `r` (they are already cleared
    /// or hold other sources, so add, never overwrite).
    fn render(&mut self, l: &mut [f32], r: &mut [f32]);

    /// Release every sounding note, as MIDI "all notes off" does (the notes
    /// still go through their release stage).
    fn all_notes_off(&mut self);

    /// The timeline frame of the next call to [`render`](Self::render), for
    /// instruments whose settings change over time. Playing live needs none of
    /// this, so the default ignores it.
    fn set_frame(&mut self, _frame: u64) {}

    /// Frames between a message and its sound; see [`mm_graph::Node::latency`].
    fn latency(&self) -> usize {
        0
    }
}

impl Instrument for Box<dyn Instrument> {
    fn event(&mut self, msg: MidiMessage) {
        (**self).event(msg)
    }
    fn scheduled(&mut self, frame: u64, msg: MidiMessage) {
        (**self).scheduled(frame, msg)
    }
    fn render(&mut self, l: &mut [f32], r: &mut [f32]) {
        (**self).render(l, r)
    }
    fn all_notes_off(&mut self) {
        (**self).all_notes_off()
    }
    fn set_frame(&mut self, frame: u64) {
        (**self).set_frame(frame)
    }
}

const LIVE_CAPACITY: usize = 256;

/// Graph node that plays a scheduled list of events into an [`Instrument`].
///
/// Each event is delivered at its exact frame: a block is rendered in pieces,
/// split at the event positions. The playhead comes from the graph's
/// `process_at`, so seeking and looping work. After a jump of the playhead
/// (anything other than "the next frame") sounding notes are released and the
/// latest controller, pitch-bend and program values before the new position
/// are re-sent, so a seek in the middle of a piece sounds right.
pub struct MidiNode<I: Instrument> {
    instrument: I,
    events: Vec<FrameEvent>,
    expected: Option<u64>,
    live: Consumer<MidiMessage>,
    live_tx: Option<Producer<MidiMessage>>,
    /// Event lists to take over, and the way back for the ones replaced, so
    /// that they are freed off the audio thread.
    swap: Option<Swap>,
}

struct Swap {
    new: Consumer<Vec<FrameEvent>>,
    old: Producer<Vec<FrameEvent>>,
}

/// Replaces what a [`MidiNode`] plays while it runs. Unlike building a new
/// node, sounding notes and their tails carry on.
pub struct EventsHandle {
    new: Producer<Vec<FrameEvent>>,
    old: Consumer<Vec<FrameEvent>>,
}

/// Replacements that can wait for the audio thread.
const SWAP_CAPACITY: usize = 4;

impl EventsHandle {
    /// Play `events`, sorted by frame, from the next block on. What lies
    /// behind the playhead is heard when it comes round again. `false` if too
    /// many replacements are waiting, which happens only while audio is not
    /// running; try again later.
    pub fn set(&mut self, events: Vec<FrameEvent>) -> bool {
        debug_assert!(events.windows(2).all(|w| w[0].frame <= w[1].frame));
        while self.old.pop().is_ok() {}
        self.new.push(events).is_ok()
    }
}

impl<I: Instrument> MidiNode<I> {
    /// `events` must be sorted by frame, as [`crate::MidiClip::schedule`]
    /// returns them.
    pub fn new(instrument: I, events: Vec<FrameEvent>) -> Self {
        debug_assert!(events.windows(2).all(|w| w[0].frame <= w[1].frame));
        let (tx, rx) = RingBuffer::new(LIVE_CAPACITY);
        Self {
            instrument,
            events,
            expected: None,
            live: rx,
            live_tx: Some(tx),
            swap: None,
        }
    }

    /// The queue for playing the instrument live (a keyboard, an on-screen
    /// piano). Messages are applied at the start of the next block, not at a
    /// frame inside it. Returns it once; keep it before adding the node to a
    /// graph.
    pub fn take_live_sender(&mut self) -> Option<Producer<MidiMessage>> {
        self.live_tx.take()
    }

    /// The handle for replacing the events. Take it before adding the node to
    /// a graph; taking another leaves the earlier one without effect.
    pub fn events_handle(&mut self) -> EventsHandle {
        let (new_tx, new_rx) = RingBuffer::new(SWAP_CAPACITY);
        // Room for every replacement that can wait, and then some.
        let (old_tx, old_rx) = RingBuffer::new(SWAP_CAPACITY * 2);
        self.swap = Some(Swap {
            new: new_rx,
            old: old_tx,
        });
        EventsHandle {
            new: new_tx,
            old: old_rx,
        }
    }

    fn take_new_events(&mut self) {
        let Some(Swap { new, old }) = &mut self.swap else {
            return;
        };
        while old.slots() > 0 {
            let Ok(events) = new.pop() else { break };
            // Cannot fail: there is a free slot and this is the only producer.
            let _ = old.push(std::mem::replace(&mut self.events, events));
        }
    }

    fn jump(&mut self, position: u64) {
        self.instrument.all_notes_off();
        for e in self.events.iter().take_while(|e| e.frame < position) {
            if matches!(
                e.msg,
                MidiMessage::ControlChange { .. }
                    | MidiMessage::PitchBend { .. }
                    | MidiMessage::ProgramChange { .. }
                    | MidiMessage::ChannelPressure { .. }
            ) {
                self.instrument.scheduled(position, e.msg);
            }
        }
    }
}

impl<I: Instrument> Node for MidiNode<I> {
    fn process(&mut self, input: &Buf, output: &mut Buf, frames: usize) {
        self.process_at(0, input, output, frames);
    }

    fn latency(&self) -> usize {
        self.instrument.latency()
    }

    fn process_at(&mut self, position: u64, _input: &Buf, out: &mut Buf, frames: usize) {
        out.l[..frames].fill(0.0);
        out.r[..frames].fill(0.0);
        self.take_new_events();
        if self.expected != Some(position) {
            self.jump(position);
        }
        self.expected = Some(position + frames as u64);
        while let Ok(msg) = self.live.pop() {
            self.instrument.event(msg);
        }

        let end = position + frames as u64;
        let mut i = self.events.partition_point(|e| e.frame < position);
        let mut done = 0usize;
        while let Some(e) = self.events.get(i).filter(|e| e.frame < end) {
            let at = (e.frame - position) as usize;
            if at > done {
                self.instrument.set_frame(position + done as u64);
                self.instrument
                    .render(&mut out.l[done..at], &mut out.r[done..at]);
                done = at;
            }
            self.instrument.scheduled(e.frame, e.msg);
            i += 1;
        }
        if done < frames {
            self.instrument.set_frame(position + done as u64);
            self.instrument
                .render(&mut out.l[done..frames], &mut out.r[done..frames]);
        }
    }
}

#[cfg(test)]
mod scheduled_tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    /// Each message, with its frame if it was scheduled.
    type Heard = Vec<(Option<u64>, MidiMessage)>;

    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Heard>>);
    impl Instrument for Log {
        fn event(&mut self, msg: MidiMessage) {
            self.0.lock().unwrap().push((None, msg));
        }
        fn scheduled(&mut self, frame: u64, msg: MidiMessage) {
            self.0.lock().unwrap().push((Some(frame), msg));
        }
        fn render(&mut self, _: &mut [f32], _: &mut [f32]) {}
        fn all_notes_off(&mut self) {}
    }

    #[test]
    fn scheduled_messages_are_told_from_live_ones_and_carry_their_frame() {
        let cc = |value| MidiMessage::ControlChange {
            channel: 0,
            controller: 1,
            value,
        };
        let log = Log::default();
        let events = [(10, 1), (70, 2)]
            .map(|(frame, v)| FrameEvent { frame, msg: cc(v) })
            .to_vec();
        let mut node = MidiNode::new(log.clone(), events);
        let mut live = node.take_live_sender().unwrap();
        let mut graph = mm_graph::GraphBuilder::new();
        let id = graph.add(node);
        let mut graph = graph.compile(id, 64).unwrap();
        live.push(cc(3)).unwrap();
        // Starting after the first event, it is chased at the start.
        graph.process_at(20, 64).unwrap();
        assert_eq!(
            *log.0.lock().unwrap(),
            [(Some(20), cc(1)), (None, cc(3)), (Some(70), cc(2))]
        );
    }
}
