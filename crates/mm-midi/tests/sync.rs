use mm_midi::sync::{ClockTempo, FrameRate, QuarterFrames, SyncMessage, Timecode};

fn tc(hours: u8, minutes: u8, seconds: u8, frames: u8, rate: FrameRate) -> Timecode {
    Timecode {
        hours,
        minutes,
        seconds,
        frames,
        rate,
    }
}

#[test]
fn messages_go_to_bytes_and_back() {
    for m in [
        SyncMessage::Clock,
        SyncMessage::Start,
        SyncMessage::Continue,
        SyncMessage::Stop,
        SyncMessage::SongPosition(12_345),
        SyncMessage::QuarterFrame(0x73),
        SyncMessage::FullFrame(tc(23, 59, 58, 24, FrameRate::Fps25)),
    ] {
        assert_eq!(SyncMessage::from_bytes(&m.to_bytes()), Some(m));
    }
    assert_eq!(SyncMessage::from_bytes(&[0x90, 60, 1]), None);
    assert_eq!(SyncMessage::from_bytes(&[0xfe]), None);
    let bad = [0xf0, 0x7f, 0x7f, 1, 1, 0, 0, 0, 30, 0xf7];
    assert_eq!(SyncMessage::from_bytes(&bad), None);
}

#[test]
fn drop_frame_keeps_to_the_clock() {
    let df = FrameRate::Fps2997Drop;
    // Frames 0 and 1 of the second minute are left out...
    assert_eq!(Timecode::from_frame_number(1799, df), tc(0, 0, 59, 29, df));
    assert_eq!(Timecode::from_frame_number(1800, df), tc(0, 1, 0, 2, df));
    // ...but not of the tenth.
    assert_eq!(Timecode::from_frame_number(17_982, df), tc(0, 10, 0, 0, df));
    let hour = Timecode::from_seconds(3600.0, df);
    assert_eq!(hour, tc(1, 0, 0, 0, df));
    for n in (0..200_000).step_by(7) {
        assert_eq!(Timecode::from_frame_number(n, df).frame_number(), n);
    }
}

#[test]
fn quarter_frames_spell_the_time_two_frames_later() {
    for rate in [
        FrameRate::Fps24,
        FrameRate::Fps25,
        FrameRate::Fps2997Drop,
        FrameRate::Fps30,
    ] {
        let sent = tc(1, 2, 3, 20, rate);
        let mut read = QuarterFrames::default();
        // Joining halfway through a set is skipped over.
        for data in &sent.quarter_frames()[3..] {
            assert_eq!(read.push(*data), None);
        }
        let got: Vec<_> = sent
            .quarter_frames()
            .into_iter()
            .filter_map(|d| read.push(d))
            .collect();
        assert_eq!(
            got,
            [Timecode::from_frame_number(sent.frame_number() + 2, rate)]
        );
    }
}

#[test]
fn the_tempo_is_measured_from_clock_ticks() {
    let mut tempo = ClockTempo::default();
    let step = 60.0 / 93.0 / 24.0;
    let mut heard = None;
    for i in 0..24 {
        heard = tempo.tick(f64::from(i) * step);
    }
    assert_eq!(heard, None);
    for i in 24..100 {
        // Half a millisecond of jitter either way.
        let jitter = if i % 2 == 0 { 5e-4 } else { -5e-4 };
        heard = tempo.tick(f64::from(i) * step + jitter);
    }
    assert!((heard.unwrap() - 93.0).abs() < 0.2, "{heard:?}");
    assert_eq!(tempo.tick(100.0), None, "a silence starts again");
}
