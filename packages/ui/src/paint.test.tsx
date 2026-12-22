import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { Meter, paintMeter, type MeterChannel } from "./Meter";
import { paintReadout } from "./Readout";

interface Fake {
  children: Fake[];
  style: Record<string, string>;
  hidden: boolean;
  attributes: Record<string, string>;
  setAttribute: (name: string, value: string) => void;
}

/** As much of an element as painting touches. */
function fake(children: Fake[] = []): Fake {
  const attributes: Record<string, string> = {};
  return { children, style: {}, hidden: false, attributes, setAttribute: (k, v) => void (attributes[k] = String(v)) };
}
const bar = () => fake([fake(), fake(), fake()]);

const loud: MeterChannel[] = [
  { peak: -3, rms: -9, hold: -1 },
  { peak: -Infinity, rms: -Infinity, hold: -Infinity },
];

describe("painting a meter without React", () => {
  it("writes what a render of the same levels would", () => {
    const meter = fake([bar(), bar()]);
    paintMeter(meter as unknown as HTMLElement, loud);
    const html = renderToStaticMarkup(<Meter label="m" channels={loud} />);
    for (const [name, value] of Object.entries(meter.attributes)) expect(html).toContain(`${name}="${value}"`);
    const [left, right] = meter.children as [Fake, Fake];
    const [peak, rms, hold] = left.children;
    expect(html).toContain(`mm-meter-peak" style="height:${peak!.style.height}"`);
    expect(html).toContain(`mm-meter-rms" style="height:${rms!.style.height}"`);
    expect(html).toContain(`style="bottom:${hold!.style.bottom}"`);
    expect(hold!.hidden).toBe(false);
    expect(right.children[2]!.hidden).toBe(true);
  });

  it("rewrites a readout's text in place, so that React's text node stays", () => {
    const node = { nodeValue: "-inf" };
    paintReadout({ firstChild: node } as unknown as HTMLElement, "-3.0");
    expect(node.nodeValue).toBe("-3.0");
  });
});
