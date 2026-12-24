//! Standard MIDI File reading and writing.

use std::collections::BTreeMap;
use std::fmt;

use crate::clip::MidiClip;
use crate::event::MidiMessage;
use crate::tempo::TempoMap;

/// Hard limit so a hostile file cannot make the parser allocate without bound.
const MAX_EVENTS: usize = 4_000_000;

#[derive(Debug, PartialEq, Eq)]
pub enum SmfError {
    NotMidi,
    Truncated,
    /// SMPTE time division is not supported.
    Smpte,
    BadData(&'static str),
    TooLarge,
}

impl fmt::Display for SmfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotMidi => write!(f, "not a Standard MIDI File"),
            Self::Truncated => write!(f, "the MIDI file ends unexpectedly"),
            Self::Smpte => write!(f, "SMPTE time division is not supported"),
            Self::BadData(what) => write!(f, "invalid MIDI data: {what}"),
            Self::TooLarge => write!(f, "the MIDI file has too many events"),
        }
    }
}
impl std::error::Error for SmfError {}

/// A parsed file: all tracks merged into one clip, plus its tempo map.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Smf {
    pub clip: MidiClip,
    pub tempo: TempoMap,
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn u8(&mut self) -> Result<u8, SmfError> {
        let b = *self.data.get(self.pos).ok_or(SmfError::Truncated)?;
        self.pos += 1;
        Ok(b)
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], SmfError> {
        let end = self.pos.checked_add(n).ok_or(SmfError::Truncated)?;
        let s = self.data.get(self.pos..end).ok_or(SmfError::Truncated)?;
        self.pos = end;
        Ok(s)
    }
    fn u16(&mut self) -> Result<u16, SmfError> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Result<u32, SmfError> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn vlq(&mut self) -> Result<u32, SmfError> {
        let mut v = 0u32;
        for _ in 0..4 {
            let b = self.u8()?;
            v = (v << 7) | (b & 0x7f) as u32;
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(SmfError::BadData("variable-length number too long"))
    }
    fn done(&self) -> bool {
        self.pos >= self.data.len()
    }
}

impl Smf {
    pub fn parse(data: &[u8]) -> Result<Smf, SmfError> {
        let mut r = Reader { data, pos: 0 };
        if r.take(4).map_err(|_| SmfError::NotMidi)? != b"MThd" {
            return Err(SmfError::NotMidi);
        }
        let header_len = r.u32()? as usize;
        if header_len < 6 {
            return Err(SmfError::BadData("short header"));
        }
        let _format = r.u16()?;
        let _tracks = r.u16()?;
        let division = r.u16()?;
        r.take(header_len - 6)?;
        if division & 0x8000 != 0 {
            return Err(SmfError::Smpte);
        }
        if division == 0 {
            return Err(SmfError::BadData("zero ticks per quarter note"));
        }

        let mut clip = MidiClip::new(division as u32);
        let mut all: Vec<(u64, MidiMessage)> = Vec::new();
        let mut tempos: Vec<(u64, u32)> = Vec::new();
        let mut end_tick = 0u64;

        while !r.done() {
            let Ok(kind) = r.take(4) else { break };
            let len = r.u32()? as usize;
            let body = r.take(len)?;
            if kind != b"MTrk" {
                continue;
            }
            parse_track(
                body,
                &mut all,
                &mut tempos,
                &mut Vec::new(),
                &mut end_tick,
                &mut None,
            )?;
            if all.len() > MAX_EVENTS {
                return Err(SmfError::TooLarge);
            }
        }
        all.sort_by_key(|e| e.0); // stable: keeps each track's own order
        for (tick, msg) in all {
            clip.push_sorted(tick, msg);
        }
        clip.length_ticks = clip.length_ticks.max(end_tick);
        let tempo = TempoMap::from_changes(division as u32, &tempos)
            .map_err(|_| SmfError::BadData("zero tempo"))?;
        Ok(Smf { clip, tempo })
    }

    /// What a file calls its channels: the name of each track that plays notes
    /// on just one. (A track playing several is usually the whole song, and its
    /// name the title.) The first such track names its channel.
    pub fn channel_names(data: &[u8]) -> Result<BTreeMap<u8, String>, SmfError> {
        let mut names = BTreeMap::new();
        let mut r = Reader { data, pos: 0 };
        if r.take(4).map_err(|_| SmfError::NotMidi)? != b"MThd" {
            return Err(SmfError::NotMidi);
        }
        let header_len = r.u32()? as usize;
        r.take(header_len)?;
        let mut events = Vec::new();
        while !r.done() {
            let Ok(kind) = r.take(4) else { break };
            let len = r.u32()? as usize;
            let body = r.take(len)?;
            if kind != b"MTrk" {
                continue;
            }
            events.clear();
            let mut name = None;
            parse_track(
                body,
                &mut events,
                &mut Vec::new(),
                &mut Vec::new(),
                &mut 0,
                &mut name,
            )?;
            let mut channels = events.iter().filter_map(|(_, msg)| match msg {
                MidiMessage::NoteOn { channel, .. } => Some(*channel),
                _ => None,
            });
            let Some(channel) = channels.next() else {
                continue;
            };
            if channels.all(|c| c == channel) {
                if let Some(name) = name.and_then(text) {
                    names.entry(channel).or_insert(name);
                }
            }
        }
        Ok(names)
    }

    /// The time signatures a file gives, in order, as (tick, beats in a bar,
    /// the note that gets the beat). Ticks are at the file's own resolution. Of
    /// several at one tick the last counts, and ones that mean nothing (no
    /// beats, a note shorter than a 128th) are left out.
    pub fn time_signatures(data: &[u8]) -> Result<Vec<(u64, u8, u8)>, SmfError> {
        let mut r = Reader { data, pos: 0 };
        if r.take(4).map_err(|_| SmfError::NotMidi)? != b"MThd" {
            return Err(SmfError::NotMidi);
        }
        let header_len = r.u32()? as usize;
        r.take(header_len)?;
        let mut found: Vec<(u64, u8, u8)> = Vec::new();
        let mut events = Vec::new();
        while !r.done() {
            let Ok(kind) = r.take(4) else { break };
            let len = r.u32()? as usize;
            let body = r.take(len)?;
            if kind != b"MTrk" {
                continue;
            }
            events.clear();
            parse_track(
                body,
                &mut events,
                &mut Vec::new(),
                &mut found,
                &mut 0,
                &mut None,
            )?;
            if found.len() > MAX_EVENTS {
                return Err(SmfError::TooLarge);
            }
        }
        found.sort_by_key(|s| s.0);
        let mut out: Vec<(u64, u8, u8)> = Vec::new();
        for s in found {
            match out.last_mut() {
                Some(last) if last.0 == s.0 => *last = s,
                _ => out.push(s),
            }
        }
        Ok(out)
    }

    /// Write a single-track (format 0) file.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut track = Vec::new();
        let mut events: Vec<(u64, u8, Vec<u8>)> = Vec::new(); // tick, order, bytes
        for &(tick, mpq) in self.tempo.changes() {
            let b = mpq.to_be_bytes();
            events.push((tick, 0, vec![0xff, 0x51, 3, b[1], b[2], b[3]]));
        }
        for e in self.clip.events() {
            let bytes = match e.msg {
                MidiMessage::NoteOn {
                    channel,
                    key,
                    velocity,
                } => vec![0x90 | channel, key, velocity],
                MidiMessage::NoteOff {
                    channel,
                    key,
                    velocity,
                } => vec![0x80 | channel, key, velocity],
                MidiMessage::ControlChange {
                    channel,
                    controller,
                    value,
                } => {
                    vec![0xb0 | channel, controller, value]
                }
                MidiMessage::ProgramChange { channel, program } => vec![0xc0 | channel, program],
                MidiMessage::PitchBend { channel, value } => {
                    let v = (value as i32 + 8192).clamp(0, 16383) as u16;
                    vec![0xe0 | channel, (v & 0x7f) as u8, (v >> 7) as u8]
                }
                MidiMessage::ChannelPressure { channel, value } => vec![0xd0 | channel, value],
                MidiMessage::PolyPressure {
                    channel,
                    key,
                    value,
                } => vec![0xa0 | channel, key, value],
            };
            events.push((e.tick, 1, bytes));
        }
        events.sort_by_key(|e| (e.0, e.1));
        let mut last = 0u64;
        for (tick, _, bytes) in events {
            write_vlq(&mut track, (tick - last) as u32);
            track.extend_from_slice(&bytes);
            last = tick;
        }
        write_vlq(
            &mut track,
            self.clip.length_ticks.saturating_sub(last) as u32,
        );
        track.extend_from_slice(&[0xff, 0x2f, 0]);

        let mut out = Vec::new();
        out.extend_from_slice(b"MThd");
        out.extend_from_slice(&6u32.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&(self.clip.ppq as u16).to_be_bytes());
        out.extend_from_slice(b"MTrk");
        out.extend_from_slice(&(track.len() as u32).to_be_bytes());
        out.extend_from_slice(&track);
        out
    }
}

fn write_vlq(out: &mut Vec<u8>, mut v: u32) {
    let mut bytes = [0u8; 5];
    let mut n = 0;
    loop {
        bytes[n] = (v & 0x7f) as u8;
        v >>= 7;
        n += 1;
        if v == 0 {
            break;
        }
    }
    for i in (0..n).rev() {
        out.push(bytes[i] | if i > 0 { 0x80 } else { 0 });
    }
}

/// Text from a meta event: UTF-8, or else the Latin-1 that older files use.
fn text(bytes: &[u8]) -> Option<String> {
    let s = match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => bytes.iter().map(|&b| char::from(b)).collect(),
    };
    let s: String = s.chars().filter(|c| !c.is_control()).collect();
    let s = s.trim();
    (!s.is_empty()).then(|| s.chars().take(100).collect())
}

fn parse_track<'a>(
    body: &'a [u8],
    out: &mut Vec<(u64, MidiMessage)>,
    tempos: &mut Vec<(u64, u32)>,
    signatures: &mut Vec<(u64, u8, u8)>,
    end_tick: &mut u64,
    name: &mut Option<&'a [u8]>,
) -> Result<(), SmfError> {
    let mut r = Reader { data: body, pos: 0 };
    let mut tick = 0u64;
    let mut running: Option<u8> = None;
    while !r.done() {
        tick = tick.saturating_add(r.vlq()? as u64);
        let mut status = r.u8()?;
        if status < 0x80 {
            // Running status: this byte is already the first data byte.
            status = running.ok_or(SmfError::BadData("data byte without status"))?;
            r.pos -= 1;
        }
        match status {
            0xff => {
                let kind = r.u8()?;
                let len = r.vlq()? as usize;
                let data = r.take(len)?;
                match kind {
                    0x2f => {
                        *end_tick = (*end_tick).max(tick);
                        return Ok(());
                    }
                    0x03 if name.is_none() => *name = Some(data),
                    // The beat is given as a power of two.
                    0x58 if len >= 2 && data[0] > 0 && data[1] <= 7 => {
                        signatures.push((tick, data[0], 1 << data[1]));
                    }
                    0x51 if len == 3 => {
                        let mpq = u32::from_be_bytes([0, data[0], data[1], data[2]]);
                        if mpq == 0 {
                            return Err(SmfError::BadData("zero tempo"));
                        }
                        tempos.push((tick, mpq));
                    }
                    _ => {}
                }
                running = None;
            }
            0xf0 | 0xf7 => {
                let len = r.vlq()? as usize;
                r.take(len)?;
                running = None;
            }
            0xf1..=0xfe => return Err(SmfError::BadData("system message in a track")),
            _ => {
                running = Some(status);
                let channel = status & 0x0f;
                match status >> 4 {
                    0x8 => {
                        let (key, velocity) = (data7(&mut r)?, data7(&mut r)?);
                        out.push((
                            tick,
                            MidiMessage::NoteOff {
                                channel,
                                key,
                                velocity,
                            },
                        ));
                    }
                    0x9 => {
                        let (key, velocity) = (data7(&mut r)?, data7(&mut r)?);
                        out.push((
                            tick,
                            MidiMessage::NoteOn {
                                channel,
                                key,
                                velocity,
                            }
                            .normalized(),
                        ));
                    }
                    0xa => {
                        let (key, value) = (data7(&mut r)?, data7(&mut r)?);
                        out.push((
                            tick,
                            MidiMessage::PolyPressure {
                                channel,
                                key,
                                value,
                            },
                        ));
                    }
                    0xb => {
                        let (controller, value) = (data7(&mut r)?, data7(&mut r)?);
                        out.push((
                            tick,
                            MidiMessage::ControlChange {
                                channel,
                                controller,
                                value,
                            },
                        ));
                    }
                    0xc => {
                        let program = data7(&mut r)?;
                        out.push((tick, MidiMessage::ProgramChange { channel, program }));
                    }
                    0xd => {
                        let value = data7(&mut r)?;
                        out.push((tick, MidiMessage::ChannelPressure { channel, value }));
                    }
                    _ => {
                        let (lo, hi) = (data7(&mut r)? as i16, data7(&mut r)? as i16);
                        out.push((
                            tick,
                            MidiMessage::PitchBend {
                                channel,
                                value: ((hi << 7) | lo) - 8192,
                            },
                        ));
                    }
                }
            }
        }
        if out.len() > MAX_EVENTS {
            return Err(SmfError::TooLarge);
        }
    }
    *end_tick = (*end_tick).max(tick);
    Ok(())
}

fn data7(r: &mut Reader) -> Result<u8, SmfError> {
    let b = r.u8()?;
    if b > 0x7f {
        return Err(SmfError::BadData("data byte above 127"));
    }
    Ok(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(division: u16, track: &[u8]) -> Vec<u8> {
        let mut v = b"MThd".to_vec();
        v.extend_from_slice(&[0, 0, 0, 6, 0, 0, 0, 1]);
        v.extend_from_slice(&division.to_be_bytes());
        v.extend_from_slice(b"MTrk");
        v.extend_from_slice(&(track.len() as u32).to_be_bytes());
        v.extend_from_slice(track);
        v
    }

    #[test]
    fn parses_running_status_and_velocity_zero_and_tempo() {
        let track = [
            0, 0xff, 0x51, 3, 0x07, 0xa1, 0x20, // tempo 500000
            0, 0x90, 60, 100, // note on
            0x60, 62, 90, // running status: second note on
            0x60, 60, 0, // velocity 0 = off (running)
            0x60, 0xe0, 0x00, 0x40, // pitch bend centre
            0, 0xff, 0x2f, 0,
        ];
        let smf = Smf::parse(&file(96, &track)).unwrap();
        assert_eq!(smf.clip.ppq, 96);
        assert_eq!(smf.tempo.bpm_at(0), 120.0);
        let ev = smf.clip.events();
        assert_eq!(ev.len(), 4);
        assert_eq!(ev[1].tick, 0x60);
        assert_eq!(
            ev[1].msg,
            MidiMessage::NoteOn {
                channel: 0,
                key: 62,
                velocity: 90
            }
        );
        assert_eq!(
            ev[2].msg,
            MidiMessage::NoteOff {
                channel: 0,
                key: 60,
                velocity: 0
            }
        );
        assert_eq!(
            ev[3].msg,
            MidiMessage::PitchBend {
                channel: 0,
                value: 0
            }
        );
        assert_eq!(smf.clip.length_ticks, 0x60 * 3);
    }

    #[test]
    fn write_then_parse_round_trips() {
        let mut clip = MidiClip::new(480);
        clip.note(0, 480, 0, 60, 100);
        clip.note(480, 240, 3, 72, 64);
        clip.push(
            100,
            MidiMessage::ControlChange {
                channel: 0,
                controller: 7,
                value: 90,
            },
        );
        clip.push(
            200,
            MidiMessage::PitchBend {
                channel: 3,
                value: -1234,
            },
        );
        clip.push(
            0,
            MidiMessage::ProgramChange {
                channel: 3,
                program: 5,
            },
        );
        clip.push(
            300,
            MidiMessage::ChannelPressure {
                channel: 3,
                value: 77,
            },
        );
        clip.push(
            400,
            MidiMessage::PolyPressure {
                channel: 3,
                key: 72,
                value: 55,
            },
        );
        clip.length_ticks = 2000;
        let tempo = TempoMap::from_changes(480, &[(0, 600_000), (960, 400_000)]).unwrap();
        let smf = Smf { clip, tempo };
        let back = Smf::parse(&smf.to_bytes()).unwrap();
        assert_eq!(back, smf);
    }

    #[test]
    fn rejects_bad_files_without_panicking() {
        assert_eq!(Smf::parse(b"RIFF....").unwrap_err(), SmfError::NotMidi);
        assert_eq!(Smf::parse(b"").unwrap_err(), SmfError::NotMidi);
        assert_eq!(
            Smf::parse(&file(0x8000 | 25, &[])).unwrap_err(),
            SmfError::Smpte
        );
        assert_eq!(
            Smf::parse(&file(0, &[])).unwrap_err(),
            SmfError::BadData("zero ticks per quarter note")
        );
        // Truncated note, and data without status.
        assert!(Smf::parse(&file(96, &[0, 0x90, 60])).is_err());
        assert!(Smf::parse(&file(96, &[0, 60, 100])).is_err());
        // A chunk that claims more bytes than exist.
        let mut v = file(96, &[0, 0xff, 0x2f, 0]);
        v.truncate(v.len() - 2);
        assert!(Smf::parse(&v).is_err());
        // Every prefix of a valid file is handled.
        let good = file(96, &[0, 0x90, 60, 100, 10, 0x80, 60, 0, 0, 0xff, 0x2f, 0]);
        for n in 0..good.len() {
            let _ = Smf::parse(&good[..n]);
        }
    }

    #[test]
    fn merges_tracks_by_time() {
        let mut v = b"MThd".to_vec();
        v.extend_from_slice(&[0, 0, 0, 6, 0, 1, 0, 2, 0, 96]);
        for track in [
            &[0u8, 0x90, 60, 100, 0x60, 0x80, 60, 0, 0, 0xff, 0x2f, 0][..],
            &[0x30, 0x91, 64, 100, 0, 0xff, 0x2f, 0][..],
        ] {
            v.extend_from_slice(b"MTrk");
            v.extend_from_slice(&(track.len() as u32).to_be_bytes());
            v.extend_from_slice(track);
        }
        let ticks: Vec<u64> = Smf::parse(&v)
            .unwrap()
            .clip
            .events()
            .iter()
            .map(|e| e.tick)
            .collect();
        assert_eq!(ticks, [0, 0x30, 0x60]);
    }

    #[test]
    fn time_signatures_are_read_from_every_track() {
        let track = |body: &[u8]| {
            let mut t = b"MTrk".to_vec();
            t.extend_from_slice(&(body.len() as u32).to_be_bytes());
            t.extend_from_slice(body);
            t
        };
        let mut file = b"MThd\0\0\0\x06\0\x01\0\x02\0\x60".to_vec();
        // 4/4, then 7/8 after 768 ticks.
        file.extend(track(&[
            0, 0xff, 0x58, 4, 4, 2, 24, 8, //
            0x86, 0x00, 0xff, 0x58, 4, 7, 3, 24, 8, //
            0, 0xff, 0x2f, 0,
        ]));
        // 3/4 at 384 in another track, and one with no beats.
        file.extend(track(&[
            0x83, 0x00, 0xff, 0x58, 4, 3, 2, 24, 8, //
            1, 0xff, 0x58, 4, 0, 2, 24, 8, //
            0, 0xff, 0x2f, 0,
        ]));
        assert_eq!(
            Smf::time_signatures(&file).unwrap(),
            [(0, 4, 4), (384, 3, 4), (768, 7, 8)]
        );
        assert!(Smf::time_signatures(b"nope").is_err());
    }
}
