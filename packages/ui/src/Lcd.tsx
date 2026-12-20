import type { ReactNode } from "react";
import { cx } from "./cx";

export interface LcdCell {
  /** Under the value, and its accessible name if the value is plain text. */
  caption: string;
  /** Characters the value's box holds, whatever is in it. */
  chars: number;
  /** A string is shown as a readout; anything else is a control of its own. */
  value: ReactNode;
  /** The larger digits, for what is read at a glance. */
  big?: boolean;
}

/** The readout in the middle of a control bar. No cell changes size as its value does. */
export function Lcd({ label, cells, className }: { label: string; cells: LcdCell[]; className?: string }) {
  return (
    <div className={cx("mm-lcd", className)} role="group" aria-label={label}>
      {cells.map((cell) => (
        <div key={cell.caption} className="mm-lcd-cell">
          <div className={cx("mm-lcd-value", cell.big && "mm-lcd-big")} style={{ width: `${cell.chars}ch` }}>
            {typeof cell.value === "string" ? <output aria-label={cell.caption}>{cell.value}</output> : cell.value}
          </div>
          <span aria-hidden>{cell.caption}</span>
        </div>
      ))}
    </div>
  );
}
