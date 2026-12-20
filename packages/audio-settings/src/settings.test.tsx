import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { AudioSettingsForm } from "./AudioSettingsForm";
import {
  bufferOptions,
  chooseDevice,
  chooseMidiPort,
  deviceKey,
  deviceOptions,
  rateOptions,
  type AudioDevice,
  type AudioState,
} from "./model";

const device = (name: string, is_default = false, host = "Alsa"): AudioDevice => ({
  host,
  name,
  is_default,
  channels: 2,
  sample_rate: 48000,
  sample_rates: [44100, 48000],
  min_buffer: 64,
  max_buffer: 1024,
});

const state: AudioState = {
  settings: {},
  devices: { outputs: [device("Built in", true), device("USB")], inputs: [device("Mic", true)] },
  actual: { output: "Built in", sample_rate: 48000, buffer_frames: 512 },
  notes: [],
};

describe("audio settings", () => {
  it("keeps showing a chosen device that is away", () => {
    const { options, value } = deviceOptions(state.devices.outputs, { output: "Gone", host: "Alsa" }, "Gone");
    expect(value).toBe(deviceKey("Alsa", "Gone"));
    expect(options.at(-1)!.label).toBe("Gone (not connected)");
  });

  it("chooses a device with its host, dropping one from another host", () => {
    const next = chooseDevice({ host: "Alsa", input: "Mic" }, "output", deviceKey("Jack", "system"));
    expect(next).toEqual({ host: "Jack", output: "system", input: null });
    expect(chooseDevice({ host: "Alsa", output: "USB" }, "output", "")).toEqual({ host: null, output: null });
  });

  it("offers what the device can do, and the current choice", () => {
    expect(rateOptions(state).options.map((o) => o.value)).toEqual(["", "44100", "48000"]);
    const odd = { ...state, settings: { sample_rate: 96000, buffer_frames: 256 } };
    expect(rateOptions(odd).value).toBe("96000");
    expect(bufferOptions(odd).options.map((o) => o.value)).toEqual(["", "64", "128", "256", "512", "1024"]);
    expect(bufferOptions(odd).options[3]!.label).toBe("256 frames (5.3 ms)");
  });

  it("shows the values in use and why they differ", () => {
    const html = renderToStaticMarkup(
      <AudioSettingsForm
        state={{ ...state, notes: ["The output device “X” is not connected"] }}
        midiInputs={[{ name: "Keys" }]}
        onChange={() => {}}
      />,
    );
    for (const text of ["512 frames", "48000 Hz", "not connected", "Keys", "MIDI inputs"]) expect(html).toContain(text);
  });

  it("chooses several MIDI inputs, and keeps one that is away", () => {
    const two = chooseMidiPort(chooseMidiPort({}, "Keys", true), "Pads", true);
    expect(two).toEqual({ midi_input: "Keys", more_midi_inputs: ["Pads"] });
    expect(chooseMidiPort(two, "Keys", false)).toEqual({ midi_input: "Pads" });
    expect(chooseMidiPort({ midi_input: "Pads" }, "Pads", false)).toEqual({ midi_input: null });
    const html = renderToStaticMarkup(<AudioSettingsForm state={{ ...state, settings: two }} midiInputs={[{ name: "Keys" }]} onChange={() => {}} />);
    expect(html).toContain("Pads (not connected)");
  });
});
