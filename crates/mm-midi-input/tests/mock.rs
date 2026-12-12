use std::sync::mpsc;
use std::time::{Duration, Instant};

use mm_midi_input::{find_port, MidiInputs, MidiMessage, MockInputs};

#[test]
fn an_open_port_delivers_timestamped_messages_until_dropped() {
    let mock = MockInputs::new(["Keys", "Pads"]);
    let source: Box<dyn MidiInputs> = Box::new(mock.clone());
    assert_eq!(source.ports().unwrap().len(), 2);
    let (tx, rx) = mpsc::channel();
    let open = source
        .connect("keys", Box::new(move |r| tx.send(r).unwrap()))
        .unwrap();
    assert_eq!(open.port().name, "Keys");

    let at = Instant::now() + Duration::from_millis(5);
    mock.send("Pads", &[0x90, 36, 90]); // not open
    mock.send_at("Keys", &[0x90, 60, 100], at);
    mock.send("Keys", &[0xf8]); // clock: dropped
    mock.send("Keys", &[0x90, 60, 0]);

    let on = rx.try_recv().unwrap();
    assert_eq!(on.at, at);
    assert_eq!(
        on.msg,
        MidiMessage::NoteOn {
            channel: 0,
            key: 60,
            velocity: 100
        }
    );
    assert!(matches!(
        rx.try_recv().unwrap().msg,
        MidiMessage::NoteOff { key: 60, .. }
    ));
    assert!(rx.try_recv().is_err());

    drop(open);
    mock.send("Keys", &[0x90, 61, 1]);
    assert!(rx.try_recv().is_err());
}

#[test]
fn ports_are_found_by_id_name_or_part_of_a_name() {
    let ports = MockInputs::new(["Launch Keys 49", "Launch Pad", "Pad"])
        .ports()
        .unwrap();
    assert_eq!(find_port(&ports, "mock:1").unwrap().name, "Launch Pad");
    assert_eq!(find_port(&ports, "Pad").unwrap().id, "mock:2");
    assert_eq!(find_port(&ports, "keys").unwrap().id, "mock:0");
    assert!(find_port(&ports, "launch").is_err(), "ambiguous");
    assert!(find_port(&ports, "organ").is_err());
    assert!(find_port(&ports, "").is_err());
}
