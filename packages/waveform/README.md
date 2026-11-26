# @mm/waveform

Caching and canvas drawing for waveforms. It has no idea of time, so your app
decides where each waveform goes, whether it measures in seconds, samples or
beats.

Peak data is a `Float32Array` of interleaved minimum and maximum values, one pair
per bucket. Your app supplies it, for example from `Peaks` in `mm-core`.

```ts
import { drawPeaks, PeakCache } from "@mm/waveform";

const cache = new PeakCache<{ x: number }>();

export function paint(
  ctx: CanvasRenderingContext2D,
  loadPeaks: () => Promise<Float32Array>,
) {
  // List everything now on screen. Other entries are dropped.
  cache.sync(
    [{ key: "clip-1", fingerprint: "version-1", meta: { x: 20 }, load: loadPeaks }],
    () => paint(ctx, loadPeaks),
  );

  const entry = cache.get("clip-1");
  if (!entry) return;
  drawPeaks(ctx, entry.data, {
    x: entry.meta.x,
    bucketWidth: 1,
    mid: 50,
    amplitude: 40,
    left: 0,
    right: ctx.canvas.width,
  });
}
```

Change the `fingerprint` when the audio or resolution changes. The old waveform
stays available while the new one loads. If loading fails, the entry has
`failed` set and empty data, and isn't retried until its fingerprint changes.

The package ships as TypeScript source.
