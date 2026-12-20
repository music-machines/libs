import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { IconToggle, Lcd, Meter, PlayIcon, Tabs, UiProvider } from "./index";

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

describe("the control bar's readouts", () => {
  it("an LCD cell's box is as wide as it says, and its value is not a live region", () => {
    const html = renderToStaticMarkup(<Lcd label="Position" cells={[{ caption: "Time", chars: 10, value: "0:00.000", big: true }, { caption: "Rate", chars: 5, value: <button>48</button> }]} />);
    expect(html).toContain('aria-label="Position"');
    expect(html).toContain("0:00.000");
    expect(html).not.toMatch(/<output|aria-live|role="status"/);
    expect(html).toContain("width:10ch");
    expect(html).toContain("<button>48</button>");
  });

  it("a horizontal meter covers its bar from the end, not from the top", () => {
    const flat = renderToStaticMarkup(<Meter label="Input level" orientation="horizontal" channels={[{ peak: -Infinity, rms: -Infinity }]} />);
    expect(flat).toContain("mm-meter-flat");
    expect(flat).toContain("width:100%");
    expect(flat).not.toContain("height:100%");
    expect(renderToStaticMarkup(<Meter label="Level" channels={[{ peak: -Infinity, rms: -Infinity }]} />)).toContain("height:100%");
  });
});
