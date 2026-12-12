use mm_midi::Smf;

/// A format 1 file made of `tracks`, each a list of events at delta time 0.
fn file(tracks: &[Vec<Vec<u8>>]) -> Vec<u8> {
    let mut out = b"MThd\0\0\0\x06\0\x01".to_vec();
    out.extend((tracks.len() as u16).to_be_bytes());
    out.extend(480u16.to_be_bytes());
    for events in tracks {
        let mut body = Vec::new();
        for e in events {
            body.push(0);
            body.extend(e);
        }
        body.extend([0, 0xff, 0x2f, 0]);
        out.extend(b"MTrk");
        out.extend((body.len() as u32).to_be_bytes());
        out.extend(body);
    }
    out
}

fn name(text: &[u8]) -> Vec<u8> {
    [&[0xff, 0x03, text.len() as u8], text].concat()
}

fn note(channel: u8) -> Vec<u8> {
    vec![0x90 | channel, 60, 100]
}

#[test]
fn a_track_that_plays_one_channel_names_it() {
    let data = file(&[
        vec![name(b"The Song")], // no notes: the title
        vec![name(b" Violins "), note(0), note(0)],
        vec![name(b"Fl\xfcte"), note(1)], // Latin-1
        vec![name(b"Second violins"), note(0)],
        vec![note(2)],
        vec![name(b"Everything"), note(3), note(4)],
    ]);
    let names = Smf::channel_names(&data).unwrap();
    assert_eq!(
        names.into_iter().collect::<Vec<_>>(),
        [(0, "Violins".to_string()), (1, "Flüte".to_string())]
    );
}

#[test]
fn junk_is_rejected() {
    assert!(Smf::channel_names(b"nonsense").is_err());
    assert!(Smf::channel_names(b"MThd\0\0\0\x06").is_err());
}
