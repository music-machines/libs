/**
 * The shapes `mm-engine` sends (`AudioState` and its parts), and what the form
 * does with them.
 */

export interface AudioSettings {
  host?: string | null;
  output?: string | null;
  input?: string | null;
  sample_rate?: number | null;
  buffer_frames?: number | null;
  midi_input?: string | null;
  /** Ports open beside `midi_input`. */
  more_midi_inputs?: string[];
}

export interface AudioDevice {
  host: string;
  name: string;
  is_default: boolean;
  channels: number;
  sample_rate: number;
  sample_rates: number[];
  min_buffer?: number | null;
  max_buffer?: number | null;
}

export interface AudioState {
  settings: AudioSettings;
  devices: { outputs: AudioDevice[]; inputs: AudioDevice[] };
  actual: {
    output?: string | null;
    input?: string | null;
    sample_rate: number;
    buffer_frames?: number | null;
    midi_input?: string | null;
  };
  notes: string[];
}

export interface Option {
  /** The value of the `<option>`; empty for "whatever the system does". */
  value: string;
  label: string;
}

const BUFFERS = [32, 64, 128, 256, 512, 1024, 2048, 4096];

/** A device's `<option>` value: names are only unique within one host. */
export const deviceKey = (host: string, name: string) => JSON.stringify([host, name]);

/** The device the settings name, if it is there. */
function named(devices: AudioDevice[], settings: AudioSettings, name: string | null | undefined) {
  return devices.find((d) => d.name === name && (!settings.host || d.host === settings.host));
}

const chosenOrDefault = (devices: AudioDevice[], settings: AudioSettings, name: string | null | undefined) =>
  named(devices, settings, name) ?? devices.find((d) => d.is_default);

export function deviceOptions(
  devices: AudioDevice[],
  settings: AudioSettings,
  name: string | null | undefined,
): { options: Option[]; value: string } {
  const hosts = new Set(devices.map((d) => d.host)).size > 1;
  const options = [
    { value: "", label: "System default" },
    ...devices.map((d) => ({ value: deviceKey(d.host, d.name), label: hosts ? `${d.name} (${d.host})` : d.name })),
  ];
  if (!name) return { options, value: "" };
  const found = named(devices, settings, name);
  if (found) return { options, value: deviceKey(found.host, found.name) };
  // Keep showing the choice while the device is away.
  const value = deviceKey(settings.host ?? "", name);
  return { options: [...options, { value, label: `${name} (not connected)` }], value };
}

/** The settings with the output or input set from a `deviceOptions` value. */
export function chooseDevice(settings: AudioSettings, which: "output" | "input", value: string): AudioSettings {
  if (!value) {
    const other = which === "output" ? settings.input : settings.output;
    return { ...settings, [which]: null, host: other ? settings.host : null };
  }
  const [host, name] = JSON.parse(value) as [string, string];
  const next: AudioSettings = { ...settings, [which]: name, host: host || null };
  // One host serves both, so a device on another one cannot stay chosen.
  if (host && settings.host && host !== settings.host) next[which === "output" ? "input" : "output"] = null;
  return next;
}

function numbers(offered: number[], chosen: number | null | undefined, label: (n: number) => string) {
  const all = chosen && !offered.includes(chosen) ? [...offered, chosen].sort((a, b) => a - b) : offered;
  return {
    options: [{ value: "", label: "Device default" }, ...all.map((n) => ({ value: String(n), label: label(n) }))],
    value: chosen ? String(chosen) : "",
  };
}

export function rateOptions(state: AudioState) {
  const { settings, devices } = state;
  const device = chosenOrDefault(devices.outputs, settings, settings.output);
  return numbers(device?.sample_rates ?? [], settings.sample_rate, (n) => `${n} Hz`);
}

export function bufferOptions(state: AudioState) {
  const { settings, devices, actual } = state;
  const device = chosenOrDefault(devices.outputs, settings, settings.output);
  const sizes = BUFFERS.filter((n) => n >= (device?.min_buffer ?? 0) && n <= (device?.max_buffer ?? Infinity));
  return numbers(sizes, settings.buffer_frames, (n) => {
    const rate = actual.sample_rate || device?.sample_rate;
    return rate ? `${n} frames (${((1000 * n) / rate).toFixed(1)} ms)` : `${n} frames`;
  });
}

export const asNumber = (value: string): number | null => (value ? Number(value) : null);

/** Every chosen MIDI input, each once. */
export function midiPorts(s: AudioSettings): string[] {
  return [...new Set([...(s.midi_input ? [s.midi_input] : []), ...(s.more_midi_inputs ?? [])])];
}

/** `s` with `name` chosen or not. */
export function chooseMidiPort(s: AudioSettings, name: string, on: boolean): AudioSettings {
  const others = midiPorts(s).filter((p) => p !== name);
  const [first, ...rest] = on ? [...others, name] : others;
  const next: AudioSettings = { ...s, midi_input: first ?? null };
  if (rest.length) next.more_midi_inputs = rest;
  else delete next.more_midi_inputs;
  return next;
}
