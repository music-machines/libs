import * as Radix from "@radix-ui/react-tabs";
import type { ReactNode } from "react";
import { cx } from "./cx";

export interface Tab {
  value: string;
  label: string;
  content: ReactNode;
}

export function Tabs({ tabs, value, onChange, label, className }: { tabs: Tab[]; value: string; onChange: (value: string) => void; label: string; className?: string }) {
  return (
    <Radix.Root className={cx("mm-tabs", className)} value={value} onValueChange={onChange}>
      <Radix.List className="mm-tabs-list" aria-label={label}>
        {tabs.map((t) => (
          <Radix.Trigger key={t.value} value={t.value} className="mm-tab">
            {t.label}
          </Radix.Trigger>
        ))}
      </Radix.List>
      {tabs.map((t) => (
        <Radix.Content key={t.value} value={t.value} className="mm-tabs-panel">
          {t.content}
        </Radix.Content>
      ))}
    </Radix.Root>
  );
}
