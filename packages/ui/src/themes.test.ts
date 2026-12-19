import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { THEMES, TRACK_COLORS, trackColor } from "./theme";

const read = (file: string) => readFileSync(new URL(file, import.meta.url), "utf8");
const palettes = THEMES.map(({ id }) => {
  const css = read(`./themes/${id}.css`);
  return { id, css, colours: new Map([...css.matchAll(/--mm-([\w-]+): (#[0-9a-f]{6});/g)].map((m) => [m[1]!, m[2]!])) };
});

/** WCAG contrast ratio of two `#rrggbb` colours. */
function contrast(a: string, b: string): number {
  const light = (hex: string) => {
    const [r, g, bl] = [1, 3, 5].map((i) => {
      const c = parseInt(hex.slice(i, i + 2), 16) / 255;
      return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
    }) as [number, number, number];
    return 0.2126 * r + 0.7152 * g + 0.0722 * bl;
  };
  const [hi, lo] = [light(a), light(b)].sort((x, y) => y - x) as [number, number];
  return (hi + 0.05) / (lo + 0.05);
}

describe("themes", () => {
  it("each palette names itself, and all define the same colours", () => {
    for (const p of palettes) {
      expect(p.css).toContain(`:root[data-theme="${p.id}"]`);
      expect([...p.colours.keys()]).toEqual([...palettes[0]!.colours.keys()]);
    }
  });

  it("the style sheet imports every palette", () => {
    const styles = read("./styles.css");
    for (const p of palettes) expect(styles).toContain(`./themes/${p.id}.css`);
  });

  it("the controls use no colour the palettes do not define", () => {
    const used = [...read("./controls.css").matchAll(/var\(--mm-([\w-]+)\)/g)].map((m) => m[1]!);
    const declared = (file: string) => [...read(file).matchAll(/--mm-([\w-]+):/g)].map((m) => m[1]!);
    // `at` is set by the fader itself.
    const known = new Set([...palettes[0]!.colours.keys(), ...declared("./tokens.css"), ...declared("./controls.css"), "at"]);
    expect(used.filter((v) => !known.has(v))).toEqual([]);
  });

  // Labels in the old interface were too faint to read.
  it.each(palettes)("$id: text and labels are readable on every surface", ({ colours }) => {
    const c = (name: string) => colours.get(name)!;
    for (const surface of ["surface-0", "surface-1", "surface-2", "surface-3"]) {
      expect(contrast(c("text"), c(surface))).toBeGreaterThanOrEqual(7);
      expect(contrast(c("text-dim"), c(surface))).toBeGreaterThanOrEqual(4.5);
    }
    expect(contrast(c("lcd-text"), c("lcd-bg"))).toBeGreaterThanOrEqual(7);
    expect(contrast(c("on-accent"), c("accent"))).toBeGreaterThanOrEqual(4.5);
    for (const fill of ["arm", "cycle", "solo", "mute"]) expect(contrast(c("on-color"), c(fill))).toBeGreaterThanOrEqual(4.5);
    for (let i = 1; i <= TRACK_COLORS; i++) expect(contrast(c("on-color"), c(`track-${i}`))).toBeGreaterThanOrEqual(4.5);
  });

  it("track colours go round", () => {
    expect(trackColor(0)).toBe("var(--mm-track-1)");
    expect(trackColor(TRACK_COLORS)).toBe(trackColor(0));
  });
});
