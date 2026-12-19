import { useRef, type CSSProperties, type KeyboardEvent } from "react";
import { cx } from "./cx";
import { DB_MARKS, dbToPosition, formatDb, keyStep, MIN_DB, MAX_DB, positionToDb } from "./scale";
import { useDrag } from "./useDrag";

export interface FaderProps {
  label: string;
  /** The level in dB; `-Infinity` is off. */
  db: number;
  onChange: (db: number) => void;
  /** `console`, the default, looks like a mixer's fader: a slot, printed marks and a ridged cap. */
  variant?: "flat" | "console";
  /** Draw the dB marks beside the track. */
  scale?: boolean;
  className?: string;
}

/** A long vertical fader on a console's dB scale. Fills the height it is given. */
export function Fader({ label, db, onChange, variant = "console", scale = true, className }: FaderProps) {
  const track = useRef<HTMLDivElement>(null);
  const position = dbToPosition(db);
  const drag = useDrag(
    () => position,
    (from, up) => onChange(positionToDb(from + up / (track.current?.clientHeight || 1))),
  );
  const onKeyDown = (e: KeyboardEvent) => {
    const next = keyStep(e.key, Math.max(db, MIN_DB), MIN_DB, MAX_DB, 0.5);
    if (next === undefined) return;
    e.preventDefault();
    e.stopPropagation();
    onChange(next <= MIN_DB ? -Infinity : next);
  };
  return (
    <div className={cx("mm-fader", `mm-fader-${variant}`, className)}>
      {scale && <DbScale />}
      <div
        {...drag}
        className="mm-fader-hit"
        role="slider"
        tabIndex={0}
        aria-orientation="vertical"
        aria-label={label}
        aria-valuemin={MIN_DB}
        aria-valuemax={MAX_DB}
        aria-valuenow={Math.max(db, MIN_DB)}
        aria-valuetext={`${formatDb(db)} dB`}
        title={`${label} ${formatDb(db)} dB`}
        onKeyDown={onKeyDown}
        onDoubleClick={() => onChange(0)}
      >
        <div ref={track} className="mm-fader-track">
          <div className="mm-fader-cap" style={{ "--mm-at": position } as CSSProperties} />
        </div>
      </div>
    </div>
  );
}

/** The marks a short scale keeps. */
const KEPT = [0, -10, -30, MIN_DB];

/** The dB marks, placed as a fader and a meter of the same height place their levels. */
export function DbScale({ className }: { className?: string }) {
  return (
    <div className={cx("mm-scale", className)} aria-hidden>
      {DB_MARKS.map((mark) => (
        <span key={mark} className={KEPT.includes(mark) ? undefined : "mm-scale-minor"} style={{ bottom: `${dbToPosition(mark) * 100}%` }}>
          {mark <= MIN_DB ? "∞" : Math.abs(mark)}
        </span>
      ))}
    </div>
  );
}
