# mm-media

Audio files in and out:

- **Decode** WAV, AIFF, FLAC, MP3, Ogg Vorbis and other formats through
  Symphonia.
- **Resample** with a band-limited resampler.
- **Export** WAV or FLAC (24-bit), MP3 or Ogg Vorbis by running `ffmpeg`.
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

A complete program is in [`examples/convert.rs`](examples/convert.rs).

## Limits and safety

- Whole files are decoded into memory as stereo. `Decoded::channels` records how
  many channels the file had.
- For files you don't trust, use `load_limited` rather than `load`. It limits the
  decoded length. A server should also limit upload size, running time and
  concurrent decodes.
- `ffmpeg` is only used to write files. It receives raw samples on standard
  input and never reads the source file. MP3 and Ogg output need its
  `libmp3lame` and `libvorbis` encoders. If you distribute `ffmpeg`, check the
  license of your build.
