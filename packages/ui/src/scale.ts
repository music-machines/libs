// The level scale of a console fader: most of the travel is around 0 dB, where it matters. A fader
// and the meter beside it share it, so that the meter's marks line up with the fader's.

/** Below this a fader is off. */
export const MIN_DB = -60;
export const MAX_DB = 6;

/** `[dB, position]`, position running from 0 (bottom) to 1 (top). */
const POINTS: [number, number][] = [
  [MIN_DB, 0],
  [-40, 0.12],
  [-30, 0.22],
  [-20, 0.36],
  [-10, 0.56],
  [-5, 0.68],
  [0, 0.8],
  [MAX_DB, 1],
];

export const DB_MARKS = [6, 0, -5, -10, -20, -30, -40, -60];

const clamp = (v: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, v));

/** The points of a scale that goes to `top`: above `MAX_DB` it takes the last tenth of the travel. */
const points = (top: number): [number, number][] =>
  top > MAX_DB ? [...POINTS.map(([db, at]): [number, number] => [db, at * 0.9]), [top, 1]] : POINTS;

function along(x: number, from: 0 | 1, to: 0 | 1, top: number): number {
  const scale = points(top);
  const i = scale.findIndex((p) => p[from] >= x);
  if (i <= 0) return scale[0]![to];
  const [a, b] = [scale[i - 1]!, scale[i]!];
  return a[to] + ((x - a[from]) / (b[from] - a[from])) * (b[to] - a[to]);
}

/** Where `db` sits, 0 to 1, on a scale up to `top`. Silence (`-Infinity`) is at the bottom. */
export const dbToPosition = (db: number, top = MAX_DB) => (db <= MIN_DB ? 0 : along(Math.min(db, top), 0, 1, top));

/** The level at a position; the very bottom is silence. */
export const positionToDb = (position: number, top = MAX_DB) => (position <= 0 ? -Infinity : along(clamp(position, 0, 1), 1, 0, top));

export const gainToDb = (gain: number) => (gain <= 0 ? -Infinity : 20 * Math.log10(gain));
export const dbToGain = (db: number) => (db === -Infinity ? 0 : 10 ** (db / 20));

export function formatDb(db: number): string {
  if (db <= MIN_DB) return "-∞";
  const r = Math.round(db * 10) / 10;
  return `${r > 0 ? "+" : ""}${r.toFixed(1)}`;
}

/** What an arrow or page key does to a value in `[min, max]`; undefined if the key is not ours. */
export function keyStep(key: string, value: number, min: number, max: number, step: number): number | undefined {
  const by: Record<string, number> = { ArrowUp: step, ArrowRight: step, ArrowDown: -step, ArrowLeft: -step, PageUp: step * 10, PageDown: -step * 10 };
  if (key === "Home") return min;
  if (key === "End") return max;
  return key in by ? clamp(value + by[key]!, min, max) : undefined;
}
