import * as Radix from "@radix-ui/react-tooltip";
import type { ReactNode } from "react";

/** Goes once around the application: tooltips share their delay through it. */
export function UiProvider({ children }: { children: ReactNode }) {
  return <Radix.Provider delayDuration={400}>{children}</Radix.Provider>;
}

/** A label over its one child, which must be able to take a ref (a plain element can). */
export function Tooltip({ text, shortcut, children }: { text: string; shortcut?: string; children: ReactNode }) {
  return (
    <Radix.Root>
      <Radix.Trigger asChild>{children}</Radix.Trigger>
      <Radix.Portal>
        <Radix.Content className="mm-tooltip" sideOffset={6}>
          {text}
          {shortcut && <kbd>{shortcut}</kbd>}
        </Radix.Content>
      </Radix.Portal>
    </Radix.Root>
  );
}
