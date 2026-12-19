import { readFileSync } from "node:fs";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { formatPan } from "./Knob";
import { DB_CHARS, DbReadout } from "./Readout";
import { formatDb, MAX_DB } from "./scale";

const EXTREMES = [-Infinity, -144, -60, -59.95, -12.5, -0.04, 0, MAX_DB, 24];

describe("readouts keep their size", () => {
  it("has the same box for every level", () => {
    const boxes = EXTREMES.map((db) => renderToStaticMarkup(<DbReadout db={db} />).replace(/>[^<]*</, "><"));
    expect(new Set(boxes).size).toBe(1);
    expect(boxes[0]).toContain(`width:${DB_CHARS}ch`);
  });

  it("fits every level and pan in its box", () => {
    for (let db = -70; db <= 24; db += 0.05) expect(formatDb(db).length).toBeLessThan(DB_CHARS);
    for (const db of EXTREMES) expect(formatDb(db).length).toBeLessThan(DB_CHARS);
    for (const pan of [-1, -0.5, 0, 0.05, 1]) expect(formatPan(pan).length).toBeLessThanOrEqual(4);
  });

  it("uses tabular digits and never wraps", () => {
    const css = readFileSync(new URL("./controls.css", import.meta.url), "utf8");
    const rule = /\.mm-readout \{[^}]*\}/.exec(css)![0];
    expect(rule).toContain("tabular-nums");
    expect(rule).toContain("nowrap");
  });
});
