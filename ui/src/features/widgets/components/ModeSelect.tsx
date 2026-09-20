import { WIDGET_MODE_LABELS, WIDGET_MODES, type ModeInfo, type WidgetMode } from "../lib/types";

export interface ModeSelectProps {
  id: string;
  value: WidgetMode;
  modes: ModeInfo[];
  disabled?: boolean;
  onChange: (mode: WidgetMode) => void;
}

/**
 * Mode picker; unavailable modes stay listed but disabled, with the
 * platform's reason. Available modes can also carry a neutral informational
 * note (never an error) explaining a partial-support caveat.
 */
export function ModeSelect({ id, value, modes, disabled, onChange }: ModeSelectProps) {
  const unavailable = (mode: WidgetMode) => modes.find((m) => m.mode === mode)?.available === false;
  const reasons = modes.filter((m) => !m.available && m.reason);
  const notes = modes.filter((m) => m.available && m.note);

  return (
    <>
      <select
        id={id}
        value={value}
        disabled={disabled}
        onChange={(event) => onChange(event.target.value as WidgetMode)}
      >
        {WIDGET_MODES.map((mode) => (
          <option key={mode} value={mode} disabled={unavailable(mode)}>
            {unavailable(mode)
              ? `${WIDGET_MODE_LABELS[mode]} (unavailable)`
              : WIDGET_MODE_LABELS[mode]}
          </option>
        ))}
      </select>
      {reasons.map((m) => (
        <span key={m.mode} className="au-widgets__hint">
          {WIDGET_MODE_LABELS[m.mode]}: {m.reason}
        </span>
      ))}
      {notes.map((m) => (
        <span key={m.mode} className="au-widgets__hint">
          {WIDGET_MODE_LABELS[m.mode]}: {m.note}
        </span>
      ))}
    </>
  );
}
