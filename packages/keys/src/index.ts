/**
 * The keyboard shortcuts every application shares, and how to match and show
 * them. A shortcut is written `Mod+Alt+Shift+Key`, where `Mod` is Ctrl, or ⌘
 * on a Mac.
 */

export interface Binding {
  label: string;
  /** The first is the one shown. */
  keys: readonly string[];
  /** Whether holding the key down should repeat the action. */
  repeats?: boolean;
}

/** Actions both applications have, with the keys they are on. Audacity's defaults. */
export const SHARED = {
  new: { label: "New", keys: ["Mod+N"] },
  open: { label: "Open…", keys: ["Mod+O"] },
  save: { label: "Save project", keys: ["Mod+S"] },
  saveAs: { label: "Save project as…", keys: ["Mod+Shift+S"] },
  import: { label: "Import audio…", keys: ["Mod+Shift+I"] },
  export: { label: "Export audio…", keys: ["Mod+Shift+E"] },
  quit: { label: "Quit", keys: ["Mod+Q"] },
  settings: { label: "Audio settings…", keys: ["Mod+,"] },

  undo: { label: "Undo", keys: ["Mod+Z"], repeats: true },
  redo: { label: "Redo", keys: ["Mod+Y", "Mod+Shift+Z"], repeats: true },
  cut: { label: "Cut", keys: ["Mod+X"] },
  copy: { label: "Copy", keys: ["Mod+C"] },
  paste: { label: "Paste", keys: ["Mod+V"] },
  duplicate: { label: "Duplicate", keys: ["Mod+D"] },
  delete: { label: "Delete", keys: ["Mod+K", "Delete", "Backspace"] },
  selectAll: { label: "Select all", keys: ["Mod+A"] },
  split: { label: "Split", keys: ["Mod+I"] },
  join: { label: "Join", keys: ["Mod+J"] },

  playStop: { label: "Play or stop", keys: ["Space", "Shift+Space"] },
  pause: { label: "Pause", keys: ["P"] },
  record: { label: "Record or stop recording", keys: ["R"] },
  loopPlay: { label: "Loop", keys: ["L"] },
  cursorProjectStart: { label: "Go to start", keys: ["Home"] },
  cursorProjectEnd: { label: "Go to end", keys: ["End"] },

  zoomIn: { label: "Zoom in", keys: ["Mod+1"], repeats: true },
  zoomNormal: { label: "Zoom normal", keys: ["Mod+2"] },
  zoomOut: { label: "Zoom out", keys: ["Mod+3"], repeats: true },
  zoomFit: { label: "Fit to width", keys: ["Mod+F"] },

  muteTrack: { label: "Mute or unmute selected track", keys: ["Shift+U"] },
  soloTrack: { label: "Solo or unsolo selected track", keys: ["Shift+S"] },
} satisfies Record<string, Binding>;

export type SharedAction = keyof typeof SHARED;

/** The parts of a keyboard event that identify a shortcut. */
export interface KeyPress {
  key: string;
  code: string;
  ctrlKey: boolean;
  metaKey: boolean;
  shiftKey: boolean;
  altKey: boolean;
}

export const isMac = (): boolean =>
  /Mac/.test((globalThis as { navigator?: { platform?: string } }).navigator?.platform ?? "");

const MODIFIERS = ["Mod", "Ctrl", "Meta", "Alt", "Shift"];

/**
 * A key press written as shortcuts are. The primary modifier of the platform is
 * `Mod`; the other one of Ctrl and Meta keeps its own name, so a press with it
 * matches no shortcut.
 */
export function keyName(e: KeyPress, mac: boolean = isMac()): string {
  let key = e.key;
  // Shift and Alt change what a letter or digit types, so name the physical key.
  const physical = /^(?:Key([A-Z])|Digit(\d))$/.exec(e.code);
  if (key === " ") key = "Space";
  else if (key.length === 1) {
    key = /^[a-z]$/i.test(key) || !physical ? key.toUpperCase() : (physical[1] ?? physical[2]!);
  }
  const mods = [
    (mac ? e.metaKey : e.ctrlKey) && "Mod",
    mac && e.ctrlKey && "Ctrl",
    !mac && e.metaKey && "Meta",
    e.altKey && "Alt",
    e.shiftKey && "Shift",
  ];
  return [...mods.filter(Boolean), key].join("+");
}

/** A shortcut with its modifiers in the order `keyName` writes them. */
function normal(shortcut: string): string {
  const parts = shortcut.split("+");
  const key = parts.pop()!;
  return [...MODIFIERS.filter((m) => parts.includes(m)), key].join("+");
}

/**
 * Look up which command of `table` a key press stands for. Throws if two
 * commands claim one shortcut.
 */
export function matcher<Id extends string>(
  table: Record<Id, { keys?: readonly string[] }>,
): (e: KeyPress, mac?: boolean) => Id | undefined {
  const byKey = new Map<string, Id>();
  for (const [id, binding] of Object.entries(table) as [Id, { keys?: readonly string[] }][]) {
    for (const key of binding.keys ?? []) {
      const taken = byKey.get(normal(key));
      if (taken !== undefined) throw new Error(`${key} is bound to both ${taken} and ${id}`);
      byKey.set(normal(key), id);
    }
  }
  return (e, mac) => byKey.get(keyName(e, mac));
}

const SHOWN: Record<string, string> = { ArrowLeft: "←", ArrowRight: "→", ArrowUp: "↑", ArrowDown: "↓" };

/** A shortcut as menus show it. */
export function showKey(shortcut: string, mac: boolean = isMac()): string {
  const parts = shortcut.split("+");
  const key = parts.pop()!;
  const mods = parts.map((m) => (m === "Mod" ? (mac ? "⌘" : "Ctrl") : m));
  return [...mods, SHOWN[key] ?? key].join("+");
}

/** A tooltip: the label with the action's first shortcut, if it has one. */
export function withKey(label: string, binding: { keys?: readonly string[] }, mac: boolean = isMac()): string {
  const key = binding.keys?.[0];
  return key ? `${label} (${showKey(key, mac)})` : label;
}
