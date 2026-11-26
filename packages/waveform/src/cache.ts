/** One waveform the view wants to show. */
export interface Wanted<Meta> {
  key: string;
  /** Changes whenever the audio or resolution does, which triggers a refetch. */
  fingerprint: string;
  /** App data about where to draw; may change without a refetch (a move). */
  meta: Meta;
  /** Interleaved min,max per bucket. Omit when there is no audio to load. */
  load?: () => Promise<Float32Array>;
}

export interface Entry<Meta> {
  fingerprint: string;
  meta: Meta;
  /** Interleaved min,max per bucket. Empty if loading failed. */
  data: Float32Array;
  failed: boolean;
}

/**
 * Waveform peaks by key. While a replacement loads, the old entry (with the
 * `meta` it was loaded for) stays available, so waveforms don't flicker.
 */
export class PeakCache<Meta> {
  private entries = new Map<string, Entry<Meta>>();
  private inflight = new Set<string>();

  get(key: string): Entry<Meta> | undefined {
    return this.entries.get(key);
  }

  /** Load what is missing or stale and forget keys that are no longer wanted. */
  sync(wanted: Iterable<Wanted<Meta>>, onUpdate: () => void) {
    const live = new Set<string>();
    for (const w of wanted) {
      live.add(w.key);
      const e = this.entries.get(w.key);
      if (e && e.fingerprint === w.fingerprint) {
        e.meta = w.meta;
        continue;
      }
      if (!w.load || this.inflight.has(w.key)) continue;
      this.inflight.add(w.key);
      const { key, fingerprint, meta } = w;
      void w
        .load()
        .then((data) => ({ data, failed: false }))
        .catch(() => ({ data: new Float32Array(), failed: true }))
        .then(({ data, failed }) => {
          this.inflight.delete(key);
          this.entries.set(key, { fingerprint, meta, data, failed });
          onUpdate();
        });
    }
    for (const k of this.entries.keys()) if (!live.has(k)) this.entries.delete(k);
  }
}
