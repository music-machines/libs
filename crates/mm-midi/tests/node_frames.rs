//! The node tells its instrument where on the timeline each render starts.

use std::sync::{Arc, Mutex};

use mm_graph::GraphBuilder;
use mm_midi::{FrameEvent, Instrument, MidiMessage, MidiNode};

struct Spy(Arc<Mutex<Vec<(u64, usize)>>>, u64);

impl Instrument for Spy {
    fn event(&mut self, _: MidiMessage) {}
    fn render(&mut self, l: &mut [f32], _: &mut [f32]) {
        self.0.lock().unwrap().push((self.1, l.len()));
    }
    fn all_notes_off(&mut self) {}
    fn set_frame(&mut self, frame: u64) {
        self.1 = frame;
    }
}

#[test]
fn every_render_is_preceded_by_its_frame() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let note = FrameEvent {
        frame: 1_030,
        msg: MidiMessage::NoteOn {
            channel: 0,
            key: 60,
            velocity: 1,
        },
    };
    // Boxed, so forwarding through `Box<dyn Instrument>` is covered too.
    let spy: Box<dyn Instrument> = Box::new(Spy(seen.clone(), 0));
    let mut g = GraphBuilder::new();
    let node = g.add(MidiNode::new(spy, vec![note]));
    let mut graph = g.compile(node, 128).unwrap();
    graph.process_at(1_000, 100).unwrap();
    graph.process_at(5_000, 10).unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        [(1_000, 30), (1_030, 70), (5_000, 10)]
    );
}
