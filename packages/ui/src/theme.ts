/** A palette file in `themes/`, chosen by `data-theme` on the root element. */
export const THEMES = [
  { id: "dark", label: "Dark" },
  { id: "catppuccin", label: "Catppuccin" },
  { id: "tokyo-night", label: "Tokyo Night" },
] as const;

export type ThemeId = (typeof THEMES)[number]["id"];

export function setTheme(id: ThemeId, root: HTMLElement = document.documentElement) {
  root.dataset.theme = id;
}

export const TRACK_COLORS = 8;

/** The palette's colour for the track at `index` (from 0), going round when there are more. */
export function trackColor(index: number): string {
  return `var(--mm-track-${(index % TRACK_COLORS) + 1})`;
}
