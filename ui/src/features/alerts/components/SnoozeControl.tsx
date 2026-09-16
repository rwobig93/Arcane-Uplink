import { useId, useState } from "react";

export interface SnoozeControlProps {
  disabled?: boolean;
  onSnooze: (untilUnixMs: number) => void;
}

const SNOOZE_PRESETS: { label: string; minutes: number }[] = [
  { label: "15 minutes", minutes: 15 },
  { label: "1 hour", minutes: 60 },
  { label: "4 hours", minutes: 4 * 60 },
  { label: "24 hours", minutes: 24 * 60 },
];

/** Snooze duration picker (plan step 3: "ack and snooze (duration picker) row
 * actions"). Emits an absolute `until_unix_ms` computed at click time. */
export function SnoozeControl({ disabled, onSnooze }: SnoozeControlProps) {
  const [minutes, setMinutes] = useState(SNOOZE_PRESETS[0].minutes);
  // Every table row mounts its own `SnoozeControl`, so the label/select pair
  // needs a per-instance id - a fixed id would duplicate across rows.
  const selectId = useId();

  return (
    <div className="au-alerts__snooze-control">
      <label className="au-alerts__visually-hidden" htmlFor={selectId}>
        Snooze duration
      </label>
      <select
        id={selectId}
        value={minutes}
        disabled={disabled}
        onChange={(e) => setMinutes(Number(e.target.value))}
      >
        {SNOOZE_PRESETS.map((preset) => (
          <option key={preset.minutes} value={preset.minutes}>
            {preset.label}
          </option>
        ))}
      </select>
      <button
        type="button"
        disabled={disabled}
        onClick={() => onSnooze(Date.now() + minutes * 60 * 1000)}
      >
        Snooze
      </button>
    </div>
  );
}
