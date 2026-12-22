use std::path::Path;

use mm_core::AudioClip;
use mm_media::{
    encode, encode_tagged, encode_with, load, load_limited, tag_args, AssetId, AssetStore,
    ExportOptions, FlacBits, Format, Mp3Quality, WavBits,
};
use mm_testdir::TestDir;

fn dir(name: &str) -> TestDir {
    TestDir::new(&format!("mm-media-{name}"))
}

fn tone(frames: usize) -> AudioClip {
    let l: Vec<f32> = (0..frames)
        .map(|i| (i as f32 / 48_000.0 * 440.0 * std::f32::consts::TAU).sin() * 0.5)
        .collect();
    AudioClip {
        sample_rate: 48_000,
        r: l.iter().map(|v| v * 0.5).collect(),
        l,
    }
}

fn rms(x: &[f32]) -> f32 {
    (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
}

#[test]
fn every_export_format_decodes_back_in_stereo_and_mono() {
    let d = dir("roundtrip");
    let clip = tone(48_000);
    for format in [Format::Wav, Format::Flac, Format::Mp3, Format::Ogg] {
        for channels in [1u16, 2] {
            let path = d.join(format!("{channels}.{}", format.extension()));
            encode(&clip, channels, format, &path, Path::new("ffmpeg")).unwrap();
            let back = load_limited(&path, u64::MAX).unwrap();
            assert_eq!(back.channels, channels as usize, "{format:?}");
            assert_eq!(back.clip.sample_rate, 48_000);
            // Lossy codecs pad the ends.
            let extra = back.clip.frames() as i64 - 48_000;
            assert!(extra.abs() < 4096, "{format:?}: {extra}");
            let expected = if channels == 1 {
                rms(&clip.l) * 0.75
            } else {
                rms(&clip.l)
            };
            let got = rms(&back.clip.l[4096..40_000]);
            assert!(
                (got - expected).abs() < 0.02,
                "{format:?} {channels}: {got}"
            );
        }
    }
}

#[test]
fn encode_reports_ffmpeg_failures() {
    let d = dir("fail");
    let missing = d.join("no/such/folder/out.wav");
    let err = encode(&tone(100), 2, Format::Wav, &missing, Path::new("ffmpeg")).unwrap_err();
    assert!(err.to_string().contains("ffmpeg failed"), "{err}");
    assert!(encode(
        &tone(1),
        6,
        Format::Wav,
        &d.join("x.wav"),
        Path::new("ffmpeg")
    )
    .is_err());
}

#[test]
fn decoding_stops_at_the_frame_limit() {
    let d = dir("limit");
    let path = d.join("a.wav");
    encode(&tone(48_000), 2, Format::Wav, &path, Path::new("ffmpeg")).unwrap();
    assert!(load_limited(&path, 48_000).is_ok());
    let err = load_limited(&path, 47_999).unwrap_err();
    assert!(err.to_string().contains("longer than"), "{err}");
    assert_eq!(load(&path).unwrap().frames(), 48_000);
}

#[test]
fn playlists_are_rejected_without_following_their_references() {
    let d = dir("playlist");
    let path = d.join("evil.m3u8");
    std::fs::write(&path, "#EXTM3U\n#EXTINF:1,\nfile:///etc/hostname\n").unwrap();
    assert!(load(&path).is_err());
}

#[test]
fn identical_bytes_are_stored_once_under_their_hash() {
    let d = dir("store");
    let store = AssetStore::open(d.join("assets")).unwrap();
    let a = store.put(&b"hello"[..]).unwrap();
    assert_eq!(a, store.put(&b"hello"[..]).unwrap());
    assert_ne!(a, store.put(&b"other"[..]).unwrap());
    assert_eq!(a.as_str(), blake3::hash(b"hello").to_hex().as_str());
    assert_eq!(std::fs::read(store.path(&a)).unwrap(), b"hello");
    assert!(store.contains(&a));
    let left_over = std::fs::read_dir(d.join("assets"))
        .unwrap()
        .filter(|e| e.as_ref().unwrap().path().is_file())
        .count();
    assert_eq!(left_over, 0, "no temporary files remain");
}

#[test]
fn a_failed_import_leaves_nothing_behind() {
    struct Broken;
    impl std::io::Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("disk on fire"))
        }
    }
    let d = dir("broken");
    let store = AssetStore::open(&d).unwrap();
    assert!(store.put(Broken).is_err());
    assert_eq!(std::fs::read_dir(&d).unwrap().count(), 0);
}

#[test]
fn asset_ids_cannot_escape_the_store() {
    for bad in ["", "../../etc/passwd", &"A".repeat(64), &"a".repeat(63)] {
        assert!(bad.parse::<AssetId>().is_err(), "{bad}");
    }
    assert!("0f".repeat(32).parse::<AssetId>().is_ok());
}

fn size(p: &Path) -> u64 {
    std::fs::metadata(p).unwrap().len()
}

fn noisy(frames: usize) -> AudioClip {
    // Deterministic noise, so compression and quality settings change sizes.
    let mut x = 12345u32;
    let mut next = || {
        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
        (x >> 8) as f32 / (1 << 24) as f32 - 0.5
    };
    let l: Vec<f32> = (0..frames).map(|_| next() * 0.5).collect();
    let r: Vec<f32> = (0..frames).map(|_| next() * 0.5).collect();
    AudioClip {
        sample_rate: 48_000,
        l,
        r,
    }
}

fn opts() -> ExportOptions {
    ExportOptions::default()
}

#[test]
fn flac_bit_depth_and_compression_level() {
    let d = dir("flac");
    let clip = noisy(48_000);
    let ff = Path::new("ffmpeg");
    let write = |name: &str, o: ExportOptions| {
        let p = d.join(name);
        encode_with(&clip, 2, Format::Flac, &o, &p, ff).unwrap();
        p
    };
    let b24 = write("24.flac", opts());
    let b16 = write(
        "16.flac",
        ExportOptions {
            flac_bits: FlacBits::Bits16,
            ..opts()
        },
    );
    assert!(size(&b16) < size(&b24), "16-bit should be smaller");
    // Lossless at the chosen depth.
    let back = load(&b16).unwrap();
    let step = 1.0 / 32_768.0;
    assert!(back
        .l
        .iter()
        .zip(&clip.l)
        .all(|(a, b)| (a - b).abs() <= step));

    let fast = write(
        "fast.flac",
        ExportOptions {
            flac_compression: 0,
            ..opts()
        },
    );
    let small = write(
        "small.flac",
        ExportOptions {
            flac_compression: 12,
            ..opts()
        },
    );
    assert!(size(&small) <= size(&fast));
    // The compression level never changes the audio.
    assert_eq!(load(&small).unwrap().l, load(&fast).unwrap().l);
}

#[test]
fn wav_bit_depths() {
    let d = dir("wav");
    let clip = tone(4_800);
    let ff = Path::new("ffmpeg");
    let mut sizes = Vec::new();
    for bits in [WavBits::Pcm16, WavBits::Pcm24, WavBits::Float32] {
        let p = d.join(format!("{bits:?}.wav"));
        let o = ExportOptions {
            wav_bits: bits,
            ..opts()
        };
        encode_with(&clip, 2, Format::Wav, &o, &p, ff).unwrap();
        sizes.push(size(&p));
        let back = load(&p).unwrap();
        assert!((rms(&back.l) - rms(&clip.l)).abs() < 0.001);
    }
    assert!(sizes[0] < sizes[1] && sizes[1] < sizes[2], "{sizes:?}");
}

#[test]
fn mp3_and_ogg_quality_settings_change_the_size() {
    let d = dir("lossy");
    let clip = noisy(48_000);
    let ff = Path::new("ffmpeg");
    let enc = |name: &str, f: Format, o: ExportOptions| {
        let p = d.join(name);
        encode_with(&clip, 2, f, &o, &p, ff).unwrap();
        size(&p)
    };
    let mp3 = |m| ExportOptions { mp3: m, ..opts() };
    assert!(
        enc("a.mp3", Format::Mp3, mp3(Mp3Quality::Vbr(0)))
            > enc("b.mp3", Format::Mp3, mp3(Mp3Quality::Vbr(9)))
    );
    assert!(
        enc("c.mp3", Format::Mp3, mp3(Mp3Quality::Cbr(256)))
            > enc("d.mp3", Format::Mp3, mp3(Mp3Quality::Cbr(64)))
    );
    let ogg = |q| ExportOptions {
        ogg_quality: q,
        ..opts()
    };
    assert!(enc("a.ogg", Format::Ogg, ogg(8.0)) > enc("b.ogg", Format::Ogg, ogg(0.0)));
}

#[test]
fn opus_export_at_several_bitrates_and_rates() {
    let d = dir("opus");
    let ff = Path::new("ffmpeg");
    let clip = noisy(48_000);
    let at = |kbps| {
        let p = d.join(format!("{kbps}.opus"));
        let o = ExportOptions {
            opus_kbps: kbps,
            ..opts()
        };
        encode_with(&clip, 2, Format::Opus, &o, &p, ff).unwrap();
        let bytes = std::fs::read(&p).unwrap();
        assert!(bytes.starts_with(b"OggS"));
        assert!(bytes.windows(8).any(|w| w == b"OpusHead"));
        bytes.len()
    };
    assert!(at(160) > at(32));

    // A rate Opus does not natively use is resampled by ffmpeg.
    let mut odd = tone(44_100);
    odd.sample_rate = 44_100;
    encode(&odd, 1, Format::Opus, &d.join("odd.opus"), ff).unwrap();
}

#[test]
fn out_of_range_settings_are_rejected_before_running_ffmpeg() {
    let d = dir("invalid");
    let clip = tone(100);
    // A missing ffmpeg would give a different error, so this proves validation came first.
    let nowhere = Path::new("/nonexistent/ffmpeg");
    let bad = [
        (
            Format::Flac,
            ExportOptions {
                flac_compression: 13,
                ..opts()
            },
        ),
        (
            Format::Mp3,
            ExportOptions {
                mp3: Mp3Quality::Vbr(10),
                ..opts()
            },
        ),
        (
            Format::Mp3,
            ExportOptions {
                mp3: Mp3Quality::Cbr(8),
                ..opts()
            },
        ),
        (
            Format::Ogg,
            ExportOptions {
                ogg_quality: 11.0,
                ..opts()
            },
        ),
        (
            Format::Opus,
            ExportOptions {
                opus_kbps: 1000,
                ..opts()
            },
        ),
    ];
    for (f, o) in bad {
        let e = encode_with(&clip, 2, f, &o, &d.join("x"), nowhere).unwrap_err();
        assert!(!e.to_string().contains("starting"), "{f:?}: {e}");
    }
}

#[test]
fn tag_arguments_are_one_name_value_pair_each() {
    let tags = [
        ("Title".to_string(), "Song -f".to_string()),
        ("bad name!".to_string(), "x".to_string()),
        ("ARTIST".to_string(), "  ".to_string()),
        ("".to_string(), "no name".to_string()),
        ("comment".to_string(), "a\u{7}b\nc".to_string()),
    ];
    assert_eq!(
        tag_args(&tags),
        [
            "-metadata",
            "title=Song -f",
            "-metadata",
            "badname=x",
            "-metadata",
            "comment=ab\nc"
        ]
    );
}

/// The tags ffmpeg reads back from `path`, as `name=value` lines: those of the
/// container, then those of its first stream, where Ogg and Opus keep theirs.
fn tags_of(path: &Path) -> String {
    let read = |map: &[&str]| {
        let out = std::process::Command::new("ffmpeg")
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
            .arg(path)
            .args(map)
            .args(["-f", "ffmetadata", "-"])
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).to_lowercase()
    };
    read(&[]) + &read(&["-map_metadata", "0:s:0"])
}

#[test]
fn tags_are_written_into_every_format() {
    let d = dir("tags");
    let clip = tone(4800);
    let tags = [
        ("title".to_string(), "Évening — Song".to_string()),
        ("artist".to_string(), "Someone".to_string()),
        ("album".to_string(), "Album".to_string()),
    ];
    for format in [
        Format::Wav,
        Format::Flac,
        Format::Mp3,
        Format::Ogg,
        Format::Opus,
    ] {
        let path = d.join(format!("t.{}", format.extension()));
        encode_tagged(
            &clip,
            clip.sample_rate,
            2,
            format,
            &ExportOptions::default(),
            &tags,
            &path,
            Path::new("ffmpeg"),
            &mut |_| true,
        )
        .unwrap();
        let got = tags_of(&path);
        for want in ["title=évening — song", "artist=someone", "album=album"] {
            assert!(got.contains(want), "{format:?}: {got}");
        }
    }
}

/// ffmpeg cuts a sample down to the step below; the two 24-bit formats have to
/// round to the nearest, as anything else writing 24 bits here does.
#[test]
fn a_sample_between_two_steps_of_24_bits_goes_to_the_nearer() {
    let d = dir("round24");
    const FULL: f32 = 8_388_608.0;
    let l: Vec<f32> = [100.75, -100.75, 5000.25, -5000.25, 0.0, FULL, -FULL * 2.0]
        .iter()
        .map(|steps| steps / FULL)
        .collect();
    let expected: Vec<f32> = [101.0, -101.0, 5000.0, -5000.0, 0.0, FULL - 1.0, -FULL]
        .iter()
        .map(|steps| steps / FULL)
        .collect();
    let clip = AudioClip {
        sample_rate: 48_000,
        r: l.clone(),
        l,
    };
    for format in [Format::Wav, Format::Flac] {
        for channels in [1u16, 2] {
            let path = d.join(format!("{channels}.{}", format.extension()));
            encode(&clip, channels, format, &path, Path::new("ffmpeg")).unwrap();
            let back = load(&path).unwrap();
            assert_eq!(back.l, expected, "{format:?}, {channels} channels");
        }
    }
}
