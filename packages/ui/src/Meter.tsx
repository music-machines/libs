import { cx } from "./cx";
import { dbToPosition, formatDb } from "./scale";

export interface MeterChannel {
  /** In dBFS; `-Infinity` is silence. */
  peak: number;
  rms: number;
  /** The highest recent peak, drawn as a line. */
  hold?: number;
}

/**
 * Bars with the RMS level solid and the peak above it lighter. One bar per channel.
 * A vertical meter fills the height it is given; a horizontal one the width.
 */
export function Meter({ label, channels, orientation = "vertical", className }: { label: string; channels: MeterChannel[]; orientation?: "vertical" | "horizontal"; className?: string }) {
  const loudest = Math.max(-Infinity, ...channels.map((c) => c.peak));
  const flat = orientation === "horizontal";
  // What is above the level is covered: from the top of an upright bar, from the end of a flat one.
  const covered = (db: number) => ({ [flat ? "width" : "height"]: `${(1 - dbToPosition(db)) * 100}%` });
  return (
    <div className={cx("mm-meter", flat && "mm-meter-flat", className)} role="meter" aria-label={label} aria-valuemin={-60} aria-valuemax={6} aria-valuenow={Math.max(-60, loudest)} aria-valuetext={`${formatDb(loudest)} dB`}>
      {channels.map((c, i) => (
        <div key={i} className="mm-meter-bar">
          {/* The gradient is the whole bar's; what is above the level is covered. */}
          <div className="mm-meter-cover mm-meter-peak" style={covered(c.peak)} />
          <div className="mm-meter-cover mm-meter-rms" style={covered(c.rms)} />
          {c.hold !== undefined && dbToPosition(c.hold) > 0 && <div className="mm-meter-hold" style={{ [flat ? "left" : "bottom"]: `${dbToPosition(c.hold) * 100}%` }} />}
        </div>
      ))}
    </div>
  );
}
