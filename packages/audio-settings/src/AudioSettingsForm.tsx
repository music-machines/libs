import { useId } from "react";
import {
  asNumber,
  bufferOptions,
  chooseDevice,
  deviceOptions,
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
  const midi = settings.midi_input ?? "";
  const midiNames = (midiInputs ?? []).map((p) => p.name);
  return (
    <div className="mm-audio-settings">
      <div className="mm-audio-settings-choices">
        <Choice label="Output device" {...output} onChange={(v) => onChange(chooseDevice(settings, "output", v))} />
        <Choice label="Input device" {...input} onChange={(v) => onChange(chooseDevice(settings, "input", v))} />
        <Choice label="Sample rate" {...rate} onChange={(v) => onChange({ ...settings, sample_rate: asNumber(v) })} />
        <Choice label="Buffer size" {...buffer} onChange={(v) => onChange({ ...settings, buffer_frames: asNumber(v) })} />
        {midiInputs && (
          <Choice
            label="MIDI input"
            value={midi}
            options={[
              { value: "", label: "None" },
              ...midiNames.map((n) => ({ value: n, label: n })),
              ...(midi && !midiNames.includes(midi) ? [{ value: midi, label: `${midi} (not connected)` }] : []),
            ]}
            onChange={(v) => onChange({ ...settings, midi_input: v || null })}
          />
        )}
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
            <dt>MIDI input</dt>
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
