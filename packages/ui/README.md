# @mm/ui

The design tokens, themes, icons and base controls `cut` and `daw` share.

```ts
import "@mm/ui/styles.css";
import { IconToggle, PlayIcon, setTheme, UiProvider } from "@mm/ui";
```

- **Tokens** are CSS variables named `--mm-*`: spacing in 4 px steps, two radii, a UI font, a
  monospace font for the LCD only (`tokens.css`).
- **Themes** are one palette file each in `src/themes/`, chosen with `setTheme`, which sets
  `data-theme` on the root element. Components read only the semantic names (`--mm-surface-2`,
  `--mm-accent`), so a new theme is a new file, an `@import` in `styles.css` and an entry in `THEMES`.
  Tests check that labels stay readable.
- **Icons** are [Phosphor](https://phosphoricons.com), re-exported from `icons.ts`. Phosphor has a
  solid weight for transport and on states, and has the studio glyphs (metronome, faders, piano keys).
- **Controls:** `IconToggle`, `Tooltip`, `Menu`, `MenuBar`, `ContextMenu`, `Tabs`. Menus, tabs and tooltips are
  [Radix](https://www.radix-ui.com/primitives) primitives with our styling, for their keyboard
  handling, focus and placement. The toggle is a plain button: `aria-pressed` needs no library.
  `UiProvider` goes around the application, for the tooltips.
- **Studio controls:** `Knob`, `Fader` (`flat`, or `console` which looks like a mixer's) and
  `Meter` (peak, RMS and hold; upright or `horizontal`). Show their values with `DbReadout` or `Readout`, whose boxes never
  change size. Fader and meter share one dB scale (`dbToPosition`), so their marks
  line up. `Lcd` is the control bar's readout, with a fixed number of characters to a cell, and the
  `mm-controlbar`, `mm-controlbar-center` and `mm-group` classes lay the bar out. Knob and fader are sliders to a screen reader and take the arrow keys.
