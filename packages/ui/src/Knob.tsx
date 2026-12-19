import type { KeyboardEvent } from "react";
import { cx } from "./cx";
import { keyStep } from "./scale";
import { useDrag } from "./useDrag";

export interface KnobProps {
  label: string;
  value: number;
  min?: number;
  max?: number;
  /** What an arrow key moves by, and what double click returns to. */
  step?: number;
  reset?: number;
  size?: number;
  format?: (value: number) => string;
  onChange: (value: number) => void;
  className?: string;
}

/** A rotary control, dragged up and down. With a range around 0, as pan has, the arc starts at the top. */
export function Knob({ label, value, min = -1, max = 1, step = 0.05, reset = 0, size = 32, format = (v) => v.toFixed(2), onChange, className }: KnobProps) {
  const clamp = (v: number) => Math.min(max, Math.max(min, v));
  const drag = useDrag(
    () => value,
    (from, up) => onChange(clamp(from + (up / 150) * (max - min))),
  );
  const angle = (v: number) => -135 + ((v - min) / (max - min)) * 270;
  const at = (deg: number, r: number) => `${16 + r * Math.sin((deg * Math.PI) / 180)} ${16 - r * Math.cos((deg * Math.PI) / 180)}`;
  const origin = min < 0 && max > 0 ? angle(0) : angle(min);
  const [a, b] = [origin, angle(value)].sort((x, y) => x - y) as [number, number];
  const onKeyDown = (e: KeyboardEvent) => {
    const next = keyStep(e.key, value, min, max, step);
    if (next === undefined) return;
    e.preventDefault();
    e.stopPropagation();
    onChange(next);
  };
  return (
    <div
      {...drag}
      className={cx("mm-knob", className)}
      role="slider"
      tabIndex={0}
      aria-label={label}
      aria-valuemin={min}
      aria-valuemax={max}
      aria-valuenow={value}
      aria-valuetext={format(value)}
      title={`${label} ${format(value)}`}
      onKeyDown={onKeyDown}
      onDoubleClick={() => onChange(reset)}
      style={{ width: size, height: size }}
    >
      <svg viewBox="0 0 32 32" aria-hidden>
        <path className="mm-knob-rail" d={`M ${at(-135, 14)} A 14 14 0 1 1 ${at(135, 14)}`} />
        {b - a > 0.5 && <path className="mm-knob-arc" d={`M ${at(a, 14)} A 14 14 0 ${b - a > 180 ? 1 : 0} 1 ${at(b, 14)}`} />}
        <circle className="mm-knob-cap" cx="16" cy="16" r="10" />
        <path className="mm-knob-pointer" d={`M ${at(angle(value), 3)} L ${at(angle(value), 10)}`} />
      </svg>
    </div>
  );
}

export const formatPan = (v: number) => (Math.abs(v) < 0.005 ? "C" : `${v < 0 ? "L" : "R"}${Math.round(Math.abs(v) * 100)}`);
