import { describe, expect, it } from "vitest";
import { DB_MARKS, dbToGain, dbToPosition, formatDb, gainToDb, keyStep, positionToDb } from "./scale";

describe("the fader scale", () => {
  it("runs from silence at the bottom to +6 at the top, rising all the way", () => {
    expect(dbToPosition(-Infinity)).toBe(0);
    expect(dbToPosition(6)).toBe(1);
    expect(dbToPosition(20)).toBe(1);
    const marks = [...DB_MARKS].reverse().map(dbToPosition);
    expect(marks).toEqual([...marks].sort((a, b) => a - b));
  });

  it("goes back from a position to the same level", () => {
    for (const db of [6, 1.5, 0, -7, -25, -50]) expect(positionToDb(dbToPosition(db))).toBeCloseTo(db);
    expect(positionToDb(0)).toBe(-Infinity);
  });

  it("converts to the engine's linear gain and back", () => {
    expect(dbToGain(0)).toBe(1);
    expect(dbToGain(-Infinity)).toBe(0);
    expect(gainToDb(0)).toBe(-Infinity);
    expect(gainToDb(dbToGain(-12))).toBeCloseTo(-12);
  });

  it("formats levels", () => {
    expect([formatDb(2), formatDb(0), formatDb(-6.04), formatDb(-Infinity)]).toEqual(["+2.0", "0.0", "-6.0", "-∞"]);
  });

  it("steps with the keyboard and stops at the ends", () => {
    expect(keyStep("ArrowUp", 5.8, -60, 6, 0.5)).toBe(6);
    expect(keyStep("PageDown", 0, -60, 6, 0.5)).toBe(-5);
    expect(keyStep("Home", 0, -60, 6, 0.5)).toBe(-60);
    expect(keyStep("a", 0, -60, 6, 0.5)).toBeUndefined();
  });
});
