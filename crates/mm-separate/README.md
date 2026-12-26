# mm-separate

Music stem separation: a `Separator` trait for a fixed-length-chunk model, overlap-add over a whole
clip (triangular blend, optional whole-track normalisation) with progress and cancel hooks, a
torch-compatible STFT, the HTDemucs spectrogram framing, and an optional ONNX Runtime backend.

Without the `ort` feature the crate has no native dependencies and builds for WebAssembly.

## Try it

```text
# once: fetch the model (about 170 MB; keep it out of the repository)
mkdir -p ~/.cache/mm-separate && curl -L -o ~/.cache/mm-separate/htdemucs_fp32.onnx \
  https://huggingface.co/Ryan5453/unblend/resolve/main/htdemucs_fp32.onnx

just separate song.mp3 out/
# or: cargo run --release -p mm-separate --features ort --example separate -- song.mp3 out/
```

This writes `out/drums.wav`, `bass.wav`, `other.wav` and `vocals.wav` (32-bit float, 44.1 kHz
stereo) and prints the wall time, the real-time factor and a sanity report. Extra options:
`--seconds N`, `--overlap F`, `--threads N`, `--model PATH`.

The first build downloads the ONNX Runtime library (through the `ort` crate).

## What was used

- Model: `htdemucs_fp32.onnx` from <https://huggingface.co/Ryan5453/unblend> (an ONNX export of
  Demucs v4 HTDemucs with the STFT outside the graph).
- Runtime: the [`ort`](https://crates.io/crates/ort) crate, 2.0.0-rc.15.
- Chunking and STFT framing follow Demucs' `apply.py` and the export notes at
  <https://github.com/Ryan5453/unblend/blob/main/onnx.md>.

**Model weights are not part of this repository and are not covered by its licence.** The page they
are downloaded from lists the `htdemucs` weight terms as "unlicensed": no licence has been granted
with them. Find out whether you may use them before you do, above all for anything you distribute or
sell.

## Tests

`cargo test -p mm-separate` runs deterministic fake-model tests for the overlap-add (odd lengths,
overlaps, normalisation, progress, cancel) and checks the STFT against a direct DFT and a round trip.
The ONNX path is exercised by running the example; there is no automated test of it yet.
