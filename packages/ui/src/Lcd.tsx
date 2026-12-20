import type { ReactNode } from "react";
import { cx } from "./cx";

export interface LcdCell {
  /** Under the value. */
  caption: string;
  /** Characters the value's box holds, whatever is in it. */
  chars: number;
  /** A string is shown as it is; anything else is a control of its own. */
  value: ReactNode;
  /** The larger digits, for what is read at a glance. */
  big?: boolean;
}

/**
 * The readout in the middle of a control bar. No cell changes size as its value does.
 * Values are plain text, not live regions: a clock must not be announced as it runs.
 */
export function Lcd({ label, cells, className }: { label: string; cells: LcdCell[]; className?: string }) {
  return (
    <div className={cx("mm-lcd", className)} role="group" aria-label={label}>
      {cells.map((cell) => (
        <div key={cell.caption} className="mm-lcd-cell">
          <div className={cx("mm-lcd-value", cell.big && "mm-lcd-big")} style={{ width: `${cell.chars}ch` }}>
            {cell.value}
          </div>
          <span className="mm-lcd-caption">{cell.caption}</span>
        </div>
      ))}
    </div>
  );
}
