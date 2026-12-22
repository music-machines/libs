import type { Ref } from "react";
import { cx } from "./cx";
import { formatDb } from "./scale";

/** Characters a level readout holds: enough for "-60.0" and "+24.0". */
export const DB_CHARS = 6;

/**
 * A number that changes while it is looked at. Its box is a fixed number of digits wide and the
 * digits are tabular, so nothing around it moves or resizes as the value changes.
 */
export function Readout({ text, chars, label, className, ref }: { text: string; chars: number; label?: string; className?: string; ref?: Ref<HTMLOutputElement> }) {
  return (
    <output ref={ref} className={cx("mm-readout", className)} aria-label={label} style={{ width: `${chars}ch` }}>
      {text}
    </output>
  );
}

export function DbReadout({ db, label, className, ref }: { db: number; label?: string; className?: string; ref?: Ref<HTMLOutputElement> }) {
  return <Readout ref={ref} text={formatDb(db)} chars={DB_CHARS} label={label} className={className} />;
}

/** New text for a readout already in the page, without rendering it again. */
export function paintReadout(readout: HTMLElement, text: string) {
  // The node React made is kept, so that a later render still finds it.
  if (readout.firstChild) readout.firstChild.nodeValue = text;
}
