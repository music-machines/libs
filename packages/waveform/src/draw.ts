/** The part of a canvas context the drawing needs. */
export interface BarCanvas {
  fillRect(x: number, y: number, w: number, h: number): void;
}

export interface WaveGeometry {
  /** Left edge of the first bucket, in pixels. */
  x: number;
  /** Width of one bucket, in pixels. */
  bucketWidth: number;
  /** Vertical centre line. */
  mid: number;
  /** Pixels for a full-scale sample. */
  amplitude: number;
  /** Only buckets touching this horizontal range are drawn. */
  left: number;
  right: number;
}

/**
 * Draw interleaved min,max pairs as bars in the current fill style. Silence
 * still shows as a one-pixel line.
 */
export function drawPeaks(ctx: BarCanvas, data: Float32Array, g: WaveGeometry) {
  const buckets = Math.floor(data.length / 2);
  const width = Math.max(1, g.bucketWidth);
  // Skip straight to the visible buckets, so long zoomed-in audio stays cheap.
  let first = 0;
  let end = buckets;
  if (g.bucketWidth > 0) {
    first = Math.max(0, Math.floor((g.left - g.x) / g.bucketWidth) - 1);
    end = Math.min(buckets, Math.ceil((g.right - g.x) / g.bucketWidth) + 1);
  }
  for (let k = first; k < end; k++) {
    const lo = data[2 * k]!;
    const hi = data[2 * k + 1]!;
    const px = g.x + k * g.bucketWidth;
    if (px + g.bucketWidth < g.left || px > g.right) continue;
    ctx.fillRect(px, g.mid - hi * g.amplitude, width, Math.max(1, (hi - lo) * g.amplitude));
  }
}
