import { useState } from "react";

import { Panel } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { useSetQuietHours } from "../hooks/useQuietHoursActions";
import {
  isQuietHoursActive,
  minuteOfDayFromDate,
  minutesToTimeInput,
  timeInputToMinutes,
} from "../lib/quietHours";

type QuietHours = generated.alerts.QuietHours;

/**
 * Global quiet hours settings (plan step 9, per the plan's Corrections:
 * "single global window only" - no per-day or per-severity options).
 */
export function QuietHoursSection({ quietHours }: { quietHours: QuietHours }) {
  const [form, setForm] = useState(quietHours);
  const { state: saveState, run: save } = useSetQuietHours();

  const activeNow = isQuietHoursActive(form, minuteOfDayFromDate(new Date()));

  return (
    <Panel title="Quiet hours">
      <form
        className="au-alerts__quiet-hours"
        onSubmit={(e) => {
          e.preventDefault();
          void save(form);
        }}
      >
        <div className="au-alerts__field au-alerts__field-row">
          <label htmlFor="quiet-hours-enabled">
            <input
              id="quiet-hours-enabled"
              type="checkbox"
              checked={form.enabled}
              onChange={(e) => setForm({ ...form, enabled: e.target.checked })}
            />
            Enabled
          </label>
          <label htmlFor="quiet-hours-start">Start</label>
          <input
            id="quiet-hours-start"
            type="time"
            value={minutesToTimeInput(form.start_minute_of_day)}
            onChange={(e) =>
              setForm({ ...form, start_minute_of_day: timeInputToMinutes(e.target.value) })
            }
          />
          <label htmlFor="quiet-hours-end">End</label>
          <input
            id="quiet-hours-end"
            type="time"
            value={minutesToTimeInput(form.end_minute_of_day)}
            onChange={(e) =>
              setForm({ ...form, end_minute_of_day: timeInputToMinutes(e.target.value) })
            }
          />
        </div>
        <p>
          {form.enabled
            ? activeNow
              ? "Quiet hours are active right now."
              : "Quiet hours are not active right now."
            : "Quiet hours are disabled - notifications are never suppressed by time of day."}
        </p>
        {saveState.status === "error" && (
          <div className="au-alerts__error">
            <p>{saveState.message}</p>
            {saveState.elevationGuidance && <p>{saveState.elevationGuidance}</p>}
          </div>
        )}
        <button type="submit" disabled={saveState.status === "pending"}>
          {saveState.status === "pending" ? "Saving..." : "Save quiet hours"}
        </button>
        {saveState.status === "success" && <span>Saved.</span>}
      </form>
    </Panel>
  );
}
