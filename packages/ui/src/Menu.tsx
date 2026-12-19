import * as Context from "@radix-ui/react-context-menu";
import * as Dropdown from "@radix-ui/react-dropdown-menu";
import * as Menubar from "@radix-ui/react-menubar";
import type { ReactNode } from "react";
import { CaretRightIcon, CheckIcon } from "./icons";

export type MenuItem =
  | "separator"
  | {
      label: string;
      shortcut?: string;
      disabled?: boolean;
      /** Show a tick column; true ticks this item. */
      checked?: boolean;
      onSelect?: () => void;
      /** Makes this a submenu. */
      items?: MenuItem[];
    };

/** Radix's dropdown and menubar share these parts under different names. */
type Parts = Pick<typeof Dropdown, "Item" | "CheckboxItem" | "ItemIndicator" | "Separator" | "Sub" | "SubTrigger" | "SubContent" | "Portal">;

function Items({ parts: P, items }: { parts: Parts; items: MenuItem[] }) {
  return items.map((item, i) => {
    if (item === "separator") return <P.Separator key={i} className="mm-menu-separator" />;
    const body = (
      <>
        <span className="mm-menu-label">{item.label}</span>
        {item.shortcut && <kbd>{item.shortcut}</kbd>}
      </>
    );
    if (item.items) {
      return (
        <P.Sub key={item.label}>
          <P.SubTrigger className="mm-menu-item" disabled={item.disabled}>
            {body}
            <CaretRightIcon aria-hidden />
          </P.SubTrigger>
          <P.Portal>
            <P.SubContent className="mm-menu">
              <Items parts={P} items={item.items} />
            </P.SubContent>
          </P.Portal>
        </P.Sub>
      );
    }
    if (item.checked !== undefined) {
      return (
        <P.CheckboxItem key={item.label} className="mm-menu-item mm-menu-checkable" checked={item.checked} disabled={item.disabled} onSelect={item.onSelect}>
          <P.ItemIndicator className="mm-menu-tick">
            <CheckIcon aria-hidden />
          </P.ItemIndicator>
          {body}
        </P.CheckboxItem>
      );
    }
    return (
      <P.Item key={item.label} className="mm-menu-item" disabled={item.disabled} onSelect={item.onSelect}>
        {body}
      </P.Item>
    );
  });
}

/**
 * A closed menu does not take the focus back to its trigger. In these applications Space plays;
 * on a focused trigger it would open the menu again.
 */
const letGo = (e: Event) => e.preventDefault();

/** A dropdown under `trigger`, which must be able to take a ref. */
export function Menu({ trigger, items }: { trigger: ReactNode; items: MenuItem[] }) {
  return (
    <Dropdown.Root>
      <Dropdown.Trigger asChild>{trigger}</Dropdown.Trigger>
      <Dropdown.Portal>
        <Dropdown.Content className="mm-menu" align="start" sideOffset={4} onCloseAutoFocus={letGo}>
          <Items parts={Dropdown} items={items} />
        </Dropdown.Content>
      </Dropdown.Portal>
    </Dropdown.Root>
  );
}

/** What a right click on `children` offers. `children` must be able to take a ref. */
export function ContextMenu({ children, items }: { children: ReactNode; items: MenuItem[] }) {
  return (
    <Context.Root>
      <Context.Trigger asChild>{children}</Context.Trigger>
      <Context.Portal>
        <Context.Content className="mm-menu" onCloseAutoFocus={letGo}>
          <Items parts={Context} items={items} />
        </Context.Content>
      </Context.Portal>
    </Context.Root>
  );
}

/** File, Edit and the like, with the arrow keys moving between them. */
export function MenuBar({ menus }: { menus: { label: string; items: MenuItem[] }[] }) {
  return (
    <Menubar.Root className="mm-menubar">
      {menus.map((menu) => (
        <Menubar.Menu key={menu.label}>
          <Menubar.Trigger className="mm-menubar-trigger">{menu.label}</Menubar.Trigger>
          <Menubar.Portal>
            <Menubar.Content className="mm-menu" align="start" sideOffset={4} onCloseAutoFocus={letGo}>
              <Items parts={Menubar} items={menu.items} />
            </Menubar.Content>
          </Menubar.Portal>
        </Menubar.Menu>
      ))}
    </Menubar.Root>
  );
}
