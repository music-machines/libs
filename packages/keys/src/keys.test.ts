import { describe, expect, it } from "vitest";
import { keyName, matcher, SHARED, showKey, withKey, type KeyPress, type SharedAction } from "./index";

const press = (key: string, code = "", mods: Partial<KeyPress> = {}): KeyPress => ({
  key,
  code,
  ctrlKey: false,
  metaKey: false,
  shiftKey: false,
  altKey: false,
  ...mods,
});

const find = matcher<SharedAction>(SHARED);

describe("shared shortcuts", () => {
  it("gives no key to two actions", () => {
    // matcher throws on a clash.
    expect(() => matcher(SHARED)).not.toThrow();
    expect(() => matcher({ a: { keys: ["Mod+Shift+K"] }, b: { keys: ["Shift+Mod+K"] } })).toThrow(/both/);
  });

  it("uses Ctrl off a Mac and Command on one", () => {
    const ctrlZ = press("z", "KeyZ", { ctrlKey: true });
    const cmdZ = press("z", "KeyZ", { metaKey: true });
    expect(find(ctrlZ, false)).toBe("undo");
    expect(find(cmdZ, false)).toBeUndefined();
    expect(find(cmdZ, true)).toBe("undo");
    expect(find(ctrlZ, true)).toBeUndefined();
    expect(showKey("Mod+Shift+S", false)).toBe("Ctrl+Shift+S");
    expect(showKey("Mod+Shift+S", true)).toBe("⌘+Shift+S");
    expect(withKey("Undo", SHARED.undo, false)).toBe("Undo (Ctrl+Z)");
    expect(withKey("Monitor", {}, false)).toBe("Monitor");
  });

  it("matches every shared key when pressed", () => {
    for (const [id, { keys }] of Object.entries(SHARED)) {
      for (const shortcut of keys) {
        const parts = shortcut.split("+");
        const key = parts.pop()!;
        const event = press(key === "Space" ? " " : key, /^\d$/.test(key) ? `Digit${key}` : `Key${key}`, {
          ctrlKey: parts.includes("Mod"),
          shiftKey: parts.includes("Shift"),
        });
        expect(find(event, false), shortcut).toBe(id);
      }
    }
  });

  it("reads letters by the layout, and by position only when a modifier changes them", () => {
    // AZERTY: the key that types "a" is where QWERTY has Q.
    expect(find(press("a", "KeyQ", { ctrlKey: true }), false)).toBe("selectAll");
    expect(keyName(press("≈", "KeyX", { metaKey: true, altKey: true }), true)).toBe("Mod+Alt+X");
  });
});
