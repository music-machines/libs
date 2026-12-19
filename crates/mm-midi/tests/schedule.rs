use std::sync::{Arc, Mutex};

use mm_graph::{Compiled, GraphBuilder};
use mm_midi::{offline, FrameEvent, Instrument, MidiClip, MidiMessage, MidiNode, TempoMap};

#[global_allocator]
static A: mm_testing::CountingAllocator = mm_testing::CountingAllocator;

/// Logs each message with the number of frames rendered before it, and writes
/// a constant so the output shows what was rendered where.
struct Probe {
    rendered: u64,
    log: Arc<Mutex<Vec<(u64, MidiMessage)>>>,
    notes_off: Arc<Mutex<u32>>,
}

impl Instrument for Probe {
    fn event(&mut self, msg: MidiMessage) {
        // Not on the real audio thread in these tests, but keep it cheap anyway.
        if let Ok(mut l) = self.log.try_lock() {
            if l.len() < l.capacity() {
                l.push((self.rendered, msg));
            }
        }
    }
    fn render(&mut self, l: &mut [f32], r: &mut [f32]) {
        for (i, (a, b)) in l.iter_mut().zip(r.iter_mut()).enumerate() {
            *a += (self.rendered + i as u64) as f32;
            *b += 1.0;
        }
        self.rendered += l.len() as u64;
    }
    fn all_notes_off(&mut self) {
        if let Ok(mut n) = self.notes_off.try_lock() {
            *n += 1;
        }
    }
}

type Log = Arc<Mutex<Vec<(u64, MidiMessage)>>>;

fn setup(events: Vec<FrameEvent>) -> (Compiled, Log, Arc<Mutex<u32>>) {
    let log: Log = Arc::new(Mutex::new(Vec::with_capacity(1000)));
    let off = Arc::new(Mutex::new(0));
    let mut g = GraphBuilder::new();
    let n = g.add(MidiNode::new(
        Probe {
            rendered: 0,
            log: log.clone(),
            notes_off: off.clone(),
        },
        events,
    ));
    (g.compile(n, 1024).unwrap(), log, off)
}

fn clip_events() -> Vec<FrameEvent> {
    let mut clip = MidiClip::new(480);
    clip.note(0, 480, 0, 60, 100); // frames 0 .. 24_000
    clip.note(481, 240, 0, 64, 100); // 24_050 ..
    clip.push(
        2_000,
        MidiMessage::ControlChange {
            channel: 0,
            controller: 7,
            value: 50,
        },
    );
    clip.schedule(&TempoMap::constant(480, 120.0), 48_000, 0)
}

#[test]
fn events_land_on_their_exact_frame_for_every_block_size() {
    let want: Vec<u64> = clip_events().iter().map(|e| e.frame).collect();
    assert_eq!(want, [0, 24_000, 24_050, 36_050, 100_000]);
    for block in [1, 7, 64, 100, 511, 512, 1000, 1024] {
        let (mut g, log, _) = setup(clip_events());
        let audio = offline::render(&mut g, 48_000, 0, 110_000, block).unwrap();
        let got: Vec<u64> = log.lock().unwrap().iter().map(|e| e.0).collect();
        assert_eq!(got, want, "block size {block}");
        // The probe's output proves the render pieces joined with no gap or overlap.
        assert!(audio.l.iter().enumerate().all(|(i, &v)| v == i as f32));
    }
}

#[test]
fn an_event_on_the_first_frame_of_a_block_and_two_on_one_frame() {
    let msg = |key| MidiMessage::NoteOn {
        channel: 0,
        key,
        velocity: 90,
    };
    let ev = vec![
        FrameEvent {
            frame: 64,
            msg: msg(1),
        },
        FrameEvent {
            frame: 64,
            msg: msg(2),
        },
        FrameEvent {
            frame: 128,
            msg: msg(3),
        },
    ];
    let (mut g, log, _) = setup(ev);
    offline::render(&mut g, 48_000, 0, 256, 64).unwrap();
    let log = log.lock().unwrap();
    assert_eq!(log.iter().map(|e| e.0).collect::<Vec<_>>(), [64, 64, 128]);
    assert_eq!(log[0].1, msg(1)); // order preserved
}

#[test]
fn seeking_releases_notes_and_resends_controllers() {
    let (mut g, log, off) = setup(clip_events());
    offline::render(&mut g, 48_000, 0, 100, 100).unwrap();
    assert_eq!(*off.lock().unwrap(), 1, "initial position counts as a jump");
    log.lock().unwrap().clear();

    // Continue seamlessly: no jump.
    offline::render(&mut g, 48_000, 100, 100, 100).unwrap();
    assert_eq!(*off.lock().unwrap(), 1);

    // Seek past the controller at frame 100_000: it is re-sent first.
    offline::render(&mut g, 48_000, 100_500, 10, 10).unwrap();
    assert_eq!(*off.lock().unwrap(), 2);
    let log = log.lock().unwrap();
    assert_eq!(log.len(), 1);
    assert!(matches!(
        log[0].1,
        MidiMessage::ControlChange {
            controller: 7,
            value: 50,
            ..
        }
    ));
}

#[test]
fn a_loop_wrap_replays_the_start_of_the_clip() {
    // The graph is told the playhead jumped back, as the transport does at a loop end.
    let (mut g, log, _) = setup(clip_events());
    offline::render(&mut g, 48_000, 0, 30_000, 512).unwrap();
    offline::render(&mut g, 48_000, 0, 100, 100).unwrap();
    let notes_on_at_zero = log
        .lock()
        .unwrap()
        .iter()
        .filter(|e| matches!(e.1, MidiMessage::NoteOn { key: 60, .. }))
        .count();
    assert_eq!(notes_on_at_zero, 2);
}

#[test]
fn live_messages_arrive_at_the_next_block() {
    let log: Log = Arc::new(Mutex::new(Vec::with_capacity(10)));
    let mut node = MidiNode::new(
        Probe {
            rendered: 0,
            log: log.clone(),
            notes_off: Arc::default(),
        },
        vec![],
    );
    let mut tx = node.take_live_sender().unwrap();
    assert!(node.take_live_sender().is_none());
    let mut g = GraphBuilder::new();
    let n = g.add(node);
    let mut g = g.compile(n, 64).unwrap();
    offline::render(&mut g, 48_000, 0, 64, 64).unwrap();
    let on = MidiMessage::NoteOn {
        channel: 0,
        key: 69,
        velocity: 100,
    };
    tx.push(on).unwrap();
    offline::render(&mut g, 48_000, 64, 64, 64).unwrap();
    assert_eq!(*log.lock().unwrap(), [(64, on)]);
}

#[test]
fn scheduling_never_allocates_on_the_audio_thread() {
    let events = clip_events();
    let mut node = MidiNode::new(
        Probe {
            rendered: 0,
            log: Arc::new(Mutex::new(Vec::new())), // capacity 0: the probe never pushes
            notes_off: Arc::default(),
        },
        events,
    );
    let _tx = node.take_live_sender();
    let mut g = GraphBuilder::new();
    let n = g.add(node);
    let mut g = g.compile(n, 512).unwrap();
    g.process_at(0, 512).unwrap(); // warm up
    let before = mm_testing::allocations();
    for i in 0..300u64 {
        // Mostly continuous, with a few seeks, over the whole clip.
        let pos = if i % 100 == 99 { 0 } else { i * 512 };
        g.process_at(pos, 512).unwrap();
    }
    assert_eq!(mm_testing::allocations() - before, 0);
}

#[test]
fn replacing_the_events_keeps_what_sounds_and_allocates_nothing() {
    let log: Log = Arc::new(Mutex::new(Vec::with_capacity(100)));
    let off = Arc::new(Mutex::new(0));
    let probe = Probe {
        rendered: 0,
        log: log.clone(),
        notes_off: off.clone(),
    };
    let note = |frame, key| FrameEvent {
        frame,
        msg: MidiMessage::NoteOn {
            channel: 0,
            key,
            velocity: 100,
        },
    };
    let mut node = MidiNode::new(probe, vec![note(0, 60)]);
    let mut events = node.events_handle();
    let mut g = GraphBuilder::new();
    let n = g.add(node);
    let mut g = g.compile(n, 512).unwrap();
    g.process_at(0, 512).unwrap();
    let released = *off.lock().unwrap();

    assert!(events.set(vec![note(0, 60), note(600, 64), note(1200, 67)]));
    let before = mm_testing::allocations();
    g.process_at(512, 512).unwrap();
    assert_eq!(mm_testing::allocations() - before, 0);
    // No jump: nothing was released, and only what lies ahead is played.
    assert_eq!(*off.lock().unwrap(), released);
    assert_eq!(log.lock().unwrap().len(), 2);
    assert_eq!(log.lock().unwrap()[1], (600, note(600, 64).msg));

    // Replacements that are never taken fill up rather than block.
    let taken = (0..10).filter(|_| events.set(Vec::new())).count();
    assert!((1..10).contains(&taken), "{taken}");
    g.process_at(1024, 512).unwrap();
    assert_eq!(log.lock().unwrap().len(), 2, "the last list is empty");
    assert!(events.set(Vec::new()));
}
