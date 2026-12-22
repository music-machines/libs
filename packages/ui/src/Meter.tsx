import type { Ref } from "react";
import { cx } from "./cx";
import { dbToPosition, formatDb } from "./scale";

export interface MeterChannel {
  /** In dBFS; `-Infinity` is silence. */
  peak: number;
  rms: number;
  /** The highest recent peak, drawn as a line. */
  hold?: number;
}

/** What is above a level is covered: from the top of an upright bar, from the end of a flat one. */
const coverage = (db: number) => `${(1 - dbToPosition(db)) * 100}%`;
const heldAt = (db: number) => `${dbToPosition(db) * 100}%`;

function reading(channels: MeterChannel[]) {
  const loudest = Math.max(-Infinity, ...channels.map((c) => c.peak));
  return { "aria-valuenow": Math.max(-60, loudest), "aria-valuetext": `${formatDb(loudest)} dB` };
}

/**
 * Show new levels on a meter already in the page, without rendering it again: for
 * levels that arrive many times a second. Give the `Meter` the element's `ref`,
 * as many channels as will be painted, a `hold` in each if hold lines will be,
 * and levels that stay the same from one render to the next.
 */
export function paintMeter(meter: HTMLElement, channels: MeterChannel[]) {
  for (const [name, value] of Object.entries(reading(channels))) meter.setAttribute(name, String(value));
  const side = meter.classList?.contains("mm-meter-flat") ? "width" : "height";
  const edge = side === "width" ? "left" : "bottom";
  channels.forEach((c, i) => {
    const [peak, rms, hold] = (meter.children[i]?.children ?? []) as unknown as HTMLElement[];
    if (!peak || !rms) return;
    peak.style[side] = coverage(c.peak);
    rms.style[side] = coverage(c.rms);
    if (!hold) return;
    hold.hidden = !(c.hold !== undefined && dbToPosition(c.hold) > 0);
    if (!hold.hidden) hold.style[edge] = heldAt(c.hold!);
  });
}

/**
 * Bars with the RMS level solid and the peak above it lighter. One bar per channel.
 * A vertical meter fills the height it is given; a horizontal one the width.
 */
export function Meter({ label, channels, orientation = "vertical", className, ref }: { label: string; channels: MeterChannel[]; orientation?: "vertical" | "horizontal"; className?: string; ref?: Ref<HTMLDivElement> }) {
  const flat = orientation === "horizontal";
  const covered = (db: number) => ({ [flat ? "width" : "height"]: coverage(db) });
  return (
    <div ref={ref} className={cx("mm-meter", flat && "mm-meter-flat", className)} role="meter" aria-label={label} aria-valuemin={-60} aria-valuemax={6} {...reading(channels)}>
      {channels.map((c, i) => (
        <div key={i} className="mm-meter-bar">
          {/* The gradient is the whole bar's; what is above the level is covered. */}
          <div className="mm-meter-cover mm-meter-peak" style={covered(c.peak)} />
          <div className="mm-meter-cover mm-meter-rms" style={covered(c.rms)} />
          {c.hold !== undefined && <div className="mm-meter-hold" hidden={dbToPosition(c.hold) <= 0} style={{ [flat ? "left" : "bottom"]: heldAt(c.hold) }} />}
        </div>
      ))}
    </div>
  );
}
