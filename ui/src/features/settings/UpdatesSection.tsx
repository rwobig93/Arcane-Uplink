import { useState, type FormEvent } from "react";

import { Badge, Panel } from "../../design";
import { usePillarQuery } from "../../app/ipc/pillars";
import type { generated } from "../../app/ipc/pillars";
import { minutesToTimeInput, timeInputToMinutes } from "../../lib/quietHours";
import { pickUpdatesResponse, updatesCommands } from "../updates/api/updatesClient";
import { useCheckNow, useSetUpdateSettings } from "../updates/hooks/useUpdatesActions";
import { useUpdateStatus } from "../updates/hooks/useUpdateStatus";
import { validateTimeInput } from "../updates/lib/validation";

type UpdateSettings = generated.updates.UpdateSettings;

function formatCheckedAt(unixMs: number | null): string {
  // Never fabricate a value: "-" means "never checked", not "just now".
  if (unixMs === null) return "-";
  return new Date(unixMs).toLocaleString();
}

/**
 * Settings > "Updates" (item 12-5): current version and last check outcome
 * come from the live `UpdateStatus` subscription (item 12-1's `Topic::Status`),
 * the check/auto-update toggles and "Auto Update Allowed Hours" window from
 * the persisted `UpdateSettings` (item 12-2's `Read Settings`/`SetSettings`).
 * The window editor reuses the shared quiet-hours helpers
 * (`ui/src/lib/quietHours.ts`) - moved there in this item since alerts'
 * own Quiet Hours and this "Auto Update Allowed Hours" window are separate
 * settings over the same wire type. Enabling `auto_update` can require
 * Windows elevation (`ConsentPolicy::update_settings_class`, item 12-2) -
 * `useConfigureCommand` already turns that `PermissionDenied` into the same
 * guidance every other privileged control in the app shows.
 */
export function UpdatesSection() {
  const status = useUpdateStatus();
  const settingsQuery = usePillarQuery("updates", updatesCommands.settings());
  const settings = pickUpdatesResponse<UpdateSettings>(settingsQuery.data, "Settings");

  const { state: checkState, run: checkNow } = useCheckNow();
  const { state: saveState, run: save } = useSetUpdateSettings();

  // `null` means "not edited yet - follow the agent's value", mirroring
  // `LocalApiSection`'s port/enabled inputs.
  const [startOverride, setStartOverride] = useState<string | null>(null);
  const [endOverride, setEndOverride] = useState<string | null>(null);

  const degraded = status.degraded ?? settingsQuery.degraded;

  if (degraded) {
    return (
      <Panel title="Updates">
        <p className="au-settings-hint">Connect to the agent to view or change update settings.</p>
      </Panel>
    );
  }

  const startValue =
    startOverride ??
    (settings ? minutesToTimeInput(settings.allowed_hours.start_minute_of_day) : "");
  const endValue =
    endOverride ?? (settings ? minutesToTimeInput(settings.allowed_hours.end_minute_of_day) : "");
  const startCheck = validateTimeInput(startValue);
  const endCheck = validateTimeInput(endValue);
  const hoursValid = startCheck.valid && endCheck.valid;

  const submitHours = (e: FormEvent) => {
    e.preventDefault();
    if (!settings || !hoursValid) return;
    void save({
      ...settings,
      allowed_hours: {
        ...settings.allowed_hours,
        start_minute_of_day: timeInputToMinutes(startValue),
        end_minute_of_day: timeInputToMinutes(endValue),
      },
    });
    setStartOverride(null);
    setEndOverride(null);
  };

  return (
    <Panel title="Updates">
      <div className="au-settings-field au-settings-field--row">
        <span>Current version: {status.data?.current ?? "-"}</span>
      </div>
      <div className="au-settings-field au-settings-field--row">
        <span>Last checked: {formatCheckedAt(status.data?.checked_at_unix_ms ?? null)}</span>
        <button
          type="button"
          disabled={checkState.status === "pending"}
          onClick={() => void checkNow()}
        >
          {checkState.status === "pending" ? "Checking..." : "Check now"}
        </button>
      </div>
      {status.data?.error && (
        <p className="au-settings-error">Last check failed: {status.data.error}</p>
      )}
      {checkState.status === "error" && (
        <div className="au-settings-error">
          <Badge tone="danger">Failed</Badge>
          <p>{checkState.message}</p>
          {checkState.elevationGuidance && <p>{checkState.elevationGuidance}</p>}
        </div>
      )}

      <div className="au-settings-field">
        <label htmlFor="updates-check-enabled">
          <input
            id="updates-check-enabled"
            type="checkbox"
            checked={settings?.check_enabled ?? false}
            disabled={!settings || saveState.status === "pending"}
            onChange={(e) =>
              settings && void save({ ...settings, check_enabled: e.target.checked })
            }
          />
          Check for updates automatically
        </label>
      </div>
      <div className="au-settings-field">
        <label htmlFor="updates-auto-update">
          <input
            id="updates-auto-update"
            type="checkbox"
            checked={settings?.auto_update ?? false}
            disabled={!settings || saveState.status === "pending"}
            onChange={(e) => settings && void save({ ...settings, auto_update: e.target.checked })}
          />
          Install updates automatically
        </label>
      </div>

      <form className="au-settings-field" onSubmit={submitHours}>
        <label>Auto Update Allowed Hours</label>
        <div className="au-settings-field--row">
          <label htmlFor="updates-hours-start">Start</label>
          <input
            id="updates-hours-start"
            type="time"
            value={startValue}
            onChange={(e) => setStartOverride(e.target.value)}
          />
          <label htmlFor="updates-hours-end">End</label>
          <input
            id="updates-hours-end"
            type="time"
            value={endValue}
            onChange={(e) => setEndOverride(e.target.value)}
          />
          <button
            type="submit"
            disabled={!settings || !hoursValid || saveState.status === "pending"}
          >
            {saveState.status === "pending" ? "Saving..." : "Save allowed hours"}
          </button>
        </div>
        {!hoursValid && <p className="au-settings-error">Enter valid start and end times.</p>}
      </form>

      {saveState.status === "error" && (
        <div className="au-settings-error">
          <Badge tone="danger">Failed</Badge>
          <p>{saveState.message}</p>
          {saveState.elevationGuidance && <p>{saveState.elevationGuidance}</p>}
        </div>
      )}
    </Panel>
  );
}
