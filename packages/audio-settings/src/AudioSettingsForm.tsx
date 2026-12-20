import { useId } from "react";
import {
  asNumber,
  bufferOptions,
  chooseDevice,
  chooseMidiPort,
  deviceOptions,
  midiPorts,
  rateOptions,
  type AudioSettings,
  type AudioState,
  type Option,
} from "./model";

function Choice(props: {
  label: string;
  value: string;
  options: Option[];
  onChange: (value: string) => void;
}) {
  const id = useId();
  return (
    <>
      <label htmlFor={id}>{props.label}</label>
      <select id={id} value={props.value} onChange={(e) => props.onChange(e.target.value)}>
        {props.options.map((o) => (
          <option key={o.value} value={o.value}>
            {o.label}
          </option>
        ))}
      </select>
    </>
  );
}

/** A box for each port, and for each chosen one that is away. */
function MidiChoices({ settings, names, onChange }: { settings: AudioSettings; names: string[]; onChange: (s: AudioSettings) => void }) {
  const chosen = midiPorts(settings);
  const away = chosen.filter((n) => !names.includes(n));
  return (
    <>
      <span>MIDI inputs</span>
      <div className="mm-audio-settings-ports" role="group" aria-label="MIDI inputs">
        {[...names, ...away].map((name) => (
          <label key={name}>
            <input type="checkbox" checked={chosen.includes(name)} onChange={(e) => onChange(chooseMidiPort(settings, name, e.target.checked))} />
            {away.includes(name) ? `${name} (not connected)` : name}
          </label>
        ))}
        {names.length + away.length === 0 && <span>None connected</span>}
      </div>
    </>
  );
}

export interface Props {
  state: AudioState;
  /** The MIDI inputs to choose from; leave out in an application without MIDI. */
  midiInputs?: { name: string }[];
  /** A choice was made. Apply it and pass the new state back. */
  onChange: (settings: AudioSettings) => void;
}

/**
 * The choices, then what is running. Plain elements with `mm-audio-settings`
 * classes, for each application to style and put in its own dialog.
 */
export function AudioSettingsForm({ state, midiInputs, onChange }: Props) {
  const { settings, devices, actual, notes } = state;
  const output = deviceOptions(devices.outputs, settings, settings.output);
  const input = deviceOptions(devices.inputs, settings, settings.input);
  const rate = rateOptions(state);
  const buffer = bufferOptions(state);
  return (
    <div className="mm-audio-settings">
      <div className="mm-audio-settings-choices">
        <Choice label="Output device" {...output} onChange={(v) => onChange(chooseDevice(settings, "output", v))} />
        <Choice label="Input device" {...input} onChange={(v) => onChange(chooseDevice(settings, "input", v))} />
        <Choice label="Sample rate" {...rate} onChange={(v) => onChange({ ...settings, sample_rate: asNumber(v) })} />
        <Choice label="Buffer size" {...buffer} onChange={(v) => onChange({ ...settings, buffer_frames: asNumber(v) })} />
        {midiInputs && <MidiChoices settings={settings} names={midiInputs.map((p) => p.name)} onChange={onChange} />}
      </div>
      <h3>In use</h3>
      <dl className="mm-audio-settings-actual">
        <dt>Output</dt>
        <dd>{actual.output ?? "none: there is no sound"}</dd>
        <dt>Input</dt>
        <dd>{actual.input ?? "not open"}</dd>
        <dt>Sample rate</dt>
        <dd>{actual.sample_rate} Hz</dd>
        <dt>Buffer</dt>
        <dd>{actual.buffer_frames ? `${actual.buffer_frames} frames` : "not known until audio has run"}</dd>
        {midiInputs && (
          <>
            <dt>MIDI inputs</dt>
            <dd>{actual.midi_input ?? "none"}</dd>
          </>
        )}
      </dl>
      {notes.length > 0 && (
        <ul className="mm-audio-settings-notes" role="status">
          {notes.map((n) => (
            <li key={n}>{n}</li>
          ))}
        </ul>
      )}
    </div>
  );
}
