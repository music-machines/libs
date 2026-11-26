use std::path::{Path, PathBuf};

use ak_core::AudioClip;
use ak_media::{encode, load, load_limited, AssetId, AssetStore, Format};

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ak-media-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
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
    let path = dir("limit").join("a.wav");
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
