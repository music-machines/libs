import { cx } from "./cx";
import { formatDb } from "./scale";

/** Characters a level readout holds: enough for "-60.0" and "+24.0". */
export const DB_CHARS = 6;

/**
 * A number that changes while it is looked at. Its box is a fixed number of digits wide and the
 * digits are tabular, so nothing around it moves or resizes as the value changes.
 */
export function Readout({ text, chars, label, className }: { text: string; chars: number; label?: string; className?: string }) {
  return (
    <output className={cx("mm-readout", className)} aria-label={label} style={{ width: `${chars}ch` }}>
      {text}
    </output>
  );
}

export function DbReadout({ db, label, className }: { db: number; label?: string; className?: string }) {
  return <Readout text={formatDb(db)} chars={DB_CHARS} label={label} className={className} />;
}
