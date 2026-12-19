import type { ButtonHTMLAttributes, ReactNode } from "react";
import { cx } from "./cx";
import type { Icon } from "./icons";
import { Tooltip } from "./Tooltip";

/** What colour "on" is. `accent` is selection; the rest are what studio gear uses. */
export type Tone = "neutral" | "accent" | "record" | "cycle" | "solo" | "mute" | "arm";

export interface IconToggleProps extends Omit<ButtonHTMLAttributes<HTMLButtonElement>, "children"> {
  /** The accessible name, and the tooltip. */
  label: string;
  shortcut?: string;
  /** An icon, or for M, S, R and I a letter in `text`. */
  icon?: Icon;
  text?: ReactNode;
  /** Draw the icon solid, as transport buttons are. */
  solid?: boolean;
  /** Leave undefined for a button that only does something, and has no on state. */
  pressed?: boolean;
  tone?: Tone;
  size?: "s" | "m" | "l";
}

/** A borderless icon button with hover and on states. Needs `UiProvider` above it. */
export function IconToggle({ label, shortcut, icon: Glyph, text, solid, pressed, tone = "neutral", size = "m", className, ...rest }: IconToggleProps) {
  return (
    <Tooltip text={label} shortcut={shortcut}>
      <button
        type="button"
        {...rest}
        className={cx("mm-toggle", `mm-toggle-${size}`, `mm-tone-${tone}`, className)}
        aria-label={label}
        aria-pressed={pressed}
      >
        {Glyph && <Glyph weight={solid || pressed ? "fill" : "regular"} aria-hidden />}
        {text}
      </button>
    </Tooltip>
  );
}
