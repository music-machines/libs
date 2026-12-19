import { cx } from "./cx";
import { dbToPosition, formatDb } from "./scale";

export interface MeterChannel {
  /** In dBFS; `-Infinity` is silence. */
  peak: number;
  rms: number;
  /** The highest recent peak, drawn as a line. */
  hold?: number;
}

/** Bars with the RMS level solid and the peak above it lighter. One bar per channel. */
export function Meter({ label, channels, className }: { label: string; channels: MeterChannel[]; className?: string }) {
  const loudest = Math.max(-Infinity, ...channels.map((c) => c.peak));
  return (
    <div className={cx("mm-meter", className)} role="meter" aria-label={label} aria-valuemin={-60} aria-valuemax={6} aria-valuenow={Math.max(-60, loudest)} aria-valuetext={`${formatDb(loudest)} dB`}>
      {channels.map((c, i) => (
        <div key={i} className="mm-meter-bar">
          {/* The gradient is the whole bar's; what is above the level is covered. */}
          <div className="mm-meter-cover mm-meter-peak" style={{ height: `${(1 - dbToPosition(c.peak)) * 100}%` }} />
          <div className="mm-meter-cover mm-meter-rms" style={{ height: `${(1 - dbToPosition(c.rms)) * 100}%` }} />
          {c.hold !== undefined && dbToPosition(c.hold) > 0 && <div className="mm-meter-hold" style={{ bottom: `${dbToPosition(c.hold) * 100}%` }} />}
        </div>
      ))}
    </div>
  );
}
