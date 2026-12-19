import { useRef, type PointerEvent } from "react";

/**
 * Vertical dragging on a control: the value moves from where it was, by how far the pointer has
 * gone, so that grabbing it never makes it jump. Shift moves a fifth as far.
 */
export function useDrag(start: () => number, move: (from: number, pixelsUp: number) => void) {
  const drag = useRef<{ y: number; from: number } | null>(null);
  return {
    onPointerDown(e: PointerEvent) {
      if (e.button !== 0) return;
      e.currentTarget.setPointerCapture(e.pointerId);
      (e.currentTarget as HTMLElement).focus();
      drag.current = { y: e.clientY, from: start() };
      e.preventDefault();
    },
    onPointerMove(e: PointerEvent) {
      const d = drag.current;
      if (d) move(d.from, (d.y - e.clientY) * (e.shiftKey ? 0.2 : 1));
    },
    onLostPointerCapture() {
      drag.current = null;
    },
  };
}
