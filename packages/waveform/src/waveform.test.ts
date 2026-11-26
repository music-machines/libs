import { expect, it, vi } from "vitest";
import { drawPeaks, PeakCache } from "./index";

const tick = () => new Promise((r) => setTimeout(r, 0));

it("loads once per fingerprint, updates meta in place and keeps stale data while reloading", async () => {
  const cache = new PeakCache<number>();
  const onUpdate = vi.fn();
  const load = vi.fn(async () => Float32Array.of(-1, 1));
  const want = (fingerprint: string, meta: number) => [{ key: "a", fingerprint, meta, load }];

  cache.sync(want("v1", 1), onUpdate);
  cache.sync(want("v1", 1), onUpdate); // already in flight
  expect(cache.get("a")).toBeUndefined();
  await tick();
  expect(load).toHaveBeenCalledTimes(1);

  cache.sync(want("v1", 2), onUpdate);
  expect(cache.get("a")?.meta).toBe(2);

  cache.sync(want("v2", 3), onUpdate);
  expect(cache.get("a")).toMatchObject({ fingerprint: "v1", meta: 2 });
  await tick();
  expect(cache.get("a")).toMatchObject({ fingerprint: "v2", meta: 3, failed: false });
  expect(onUpdate).toHaveBeenCalledTimes(2);

  cache.sync([], onUpdate);
  expect(cache.get("a")).toBeUndefined();
});

it("records a failed load without retrying the same audio", async () => {
  const cache = new PeakCache<null>();
  const load = vi.fn(() => Promise.reject(new Error("gone")));
  const want = [{ key: "a", fingerprint: "v1", meta: null, load }];
  cache.sync(want, () => {});
  await tick();
  cache.sync(want, () => {});
  expect(cache.get("a")?.failed).toBe(true);
  expect(load).toHaveBeenCalledTimes(1);
});

it("draws only the visible buckets, with a minimum size", () => {
  const bars: number[][] = [];
  const data = new Float32Array(2000); // 1000 silent buckets
  data.set([-0.5, 1], 2 * 500);
  drawPeaks({ fillRect: (...a) => bars.push(a) }, data, {
    x: 0, bucketWidth: 2, mid: 100, amplitude: 10, left: 1000, right: 1004,
  });
  expect(bars.map((b) => b[0])).toEqual([998, 1000, 1002, 1004]);
  expect(bars[1]).toEqual([1000, 90, 2, 15]);
  expect(bars[0]![3]).toBe(1);
});
