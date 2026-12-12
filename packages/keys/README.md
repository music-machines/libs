# @mm/keys

The keyboard shortcuts `cut` and `daw` share, in one table (`SHARED`), so the
two cannot drift apart. The defaults are Audacity's. `Mod` is Ctrl, or ⌘ on a
Mac.

```ts
import { matcher, SHARED, withKey } from "@mm/keys";

const commandFor = matcher(SHARED); // add your own commands to the table
window.addEventListener("keydown", (e) => {
  const id = commandFor(e);
  if (id) e.preventDefault();
});
button.title = withKey("Undo", SHARED.undo); // "Undo (Ctrl+Z)"
```

| Action | Keys |
|---|---|
| New, Open, Save, Save as | Mod+N, Mod+O, Mod+S, Mod+Shift+S |
| Import, Export, Quit | Mod+Shift+I, Mod+Shift+E, Mod+Q |
| Audio settings | Mod+, |
| Undo, Redo | Mod+Z, Mod+Y or Mod+Shift+Z |
| Cut, Copy, Paste, Duplicate | Mod+X, Mod+C, Mod+V, Mod+D |
| Delete | Mod+K, Delete or Backspace |
| Select all, Split | Mod+A, Mod+I |
| Play or stop, Pause | Space or Shift+Space, P |
| Record, Loop | R, L |
| Go to start, Go to end | Home, End |
| Zoom in, normal, out, fit | Mod+1, Mod+2, Mod+3, Mod+F |
| Mute track, Solo track | Shift+U, Shift+S |
