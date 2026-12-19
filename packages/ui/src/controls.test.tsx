import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { IconToggle, PlayIcon, Tabs, UiProvider } from "./index";

describe("base controls", () => {
  it("an icon toggle is a named button that says whether it is on", () => {
    const html = renderToStaticMarkup(
      <UiProvider>
        <IconToggle label="Play" icon={PlayIcon} pressed tone="accent" />
        <IconToggle label="Rewind" icon={PlayIcon} />
      </UiProvider>,
    );
    expect(html).toContain('aria-label="Play"');
    expect(html).toContain('aria-pressed="true"');
    // A button that only acts has no pressed state at all.
    expect(html.match(/aria-pressed/g)).toHaveLength(1);
  });

  it("tabs show only the chosen panel's content", () => {
    const html = renderToStaticMarkup(
      <Tabs label="Bottom pane" value="b" onChange={() => {}} tabs={[{ value: "a", label: "Mixer", content: "strips" }, { value: "b", label: "Editor", content: "notes" }]} />,
    );
    expect(html).toContain("notes");
    expect(html).not.toContain("strips");
  });
});
