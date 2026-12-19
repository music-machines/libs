# mm-media

Audio files in and out:

- **Decode** WAV, AIFF, FLAC, MP3, Ogg Vorbis and other formats through
  Symphonia.
- **Resample** with a band-limited resampler.
- **Export** WAV, FLAC, MP3, Ogg Vorbis or Opus by running `ffmpeg`, with
  per-format settings.
- **Store** files by the BLAKE3 hash of their contents with `AssetStore`.

```rust,no_run
use std::path::Path;
use mm_media::{encode, load_limited, resample, Format};

fn main() -> anyhow::Result<()> {
    // Stop after ten minutes of 48 kHz audio.
    let decoded = load_limited("input.mp3", 48_000 * 600)?;
    let clip = resample(&decoded.clip, 48_000)?;
    encode(&clip, 2, Format::Flac, Path::new("output.flac"), Path::new("ffmpeg"))?;
    Ok(())
}
```

## Export settings

`encode` uses the defaults. `encode_with` takes an `ExportOptions`:

| Setting | Values | Default |
|---|---|---|
| `wav_bits` | `Pcm16`, `Pcm24`, `Float32` | `Pcm24` |
| `flac_bits` | `Bits16`, `Bits24` | `Bits24` |
| `flac_compression` | 0 (fast) to 12 (smallest); the audio is identical | 5 |
| `mp3` | `Vbr(0..=9)` (0 is best) or `Cbr(32..=320)` kb/s | `Vbr(2)` |
| `ogg_quality` | -1.0 to 10.0 | 5.0 |
| `opus_kbps` | 6 to 510 | 128 |

```rust,no_run
use std::path::Path;
use mm_core::AudioClip;
use mm_media::{encode_with, ExportOptions, FlacBits, Format};

fn save(clip: &AudioClip) -> anyhow::Result<()> {
    let options = ExportOptions {
        flac_bits: FlacBits::Bits16,
        flac_compression: 8,
        ..ExportOptions::default()
    };
    encode_with(clip, 2, Format::Flac, &options, Path::new("out.flac"), Path::new("ffmpeg"))
}
```

Out-of-range values are rejected before `ffmpeg` starts. `Format::Opus` writes
`.opus` (Opus in Ogg) and needs an `ffmpeg` built with `libopus`; Opus always
runs at 48 kHz, so ffmpeg resamples other rates. Symphonia cannot decode Opus,
so `load` does not read these files back. Dithering when reducing bit depth is
not applied: 16-bit output is rounded by ffmpeg's converter.

## Progress and cancelling

`load_limited_with`, `resample_with` and `encode_with_progress` take a callback
that is told how far the work has got, from 0 to 1, and returns `false` to stop
it. The function then fails with `Cancelled`. Some MP3 files don't say how long
they are; decoding them reports 0 until it is done.

A complete program is in [`examples/convert.rs`](examples/convert.rs).

## Limits and safety

- Whole files are decoded into memory as stereo. `Decoded::channels` records how
  many channels the file had.
- For files you don't trust, use `load_limited` rather than `load`. It limits the
  decoded length. A server should also limit upload size, running time and
  concurrent decodes.
- `ffmpeg` is only used to write files. It receives raw samples on standard
  input and never reads the source file. MP3, Ogg and Opus output need its
  `libmp3lame`, `libvorbis` and `libopus` encoders. If you distribute `ffmpeg`, check the
  license of your build.

## Long files

`MediaLibrary::stream_over(seconds, dir)` keeps files longer than `seconds` on
disk: they are decoded and resampled into an unnamed file in `dir` as they are
read, so they are never whole in memory. `MediaLibrary::source` gives something
to play either kind from. For live playback that is a `StreamCache`, which the
audio thread reads without blocking; keep it filled from another thread with a
`Schedule`. For offline renders, take the source from `MediaLibrary::offline`.

`load_streaming_with` loads one file that way with progress, cancellation and a
length limit, and `StreamFile::open` reads audio that is already on disk as raw
32-bit floats (the data of a float WAV file) without copying it.
`resample_streaming` converts the rate of any source the same way.
