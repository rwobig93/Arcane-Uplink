import type { generated } from "../app/ipc/pillars";

type QuietHours = generated.alerts.QuietHours;

export const MINUTES_PER_DAY = 24 * 60;

/** `minuteOfDay` -> `"HH:MM"` for an `<input type="time">`. */
export function minutesToTimeInput(minuteOfDay: number): string {
  const clamped = ((minuteOfDay % MINUTES_PER_DAY) + MINUTES_PER_DAY) % MINUTES_PER_DAY;
  const hours = Math.floor(clamped / 60)
    .toString()
    .padStart(2, "0");
  const minutes = (clamped % 60).toString().padStart(2, "0");
  return `${hours}:${minutes}`;
}

/** `"HH:MM"` (from an `<input type="time">`) -> `minuteOfDay`. */
export function timeInputToMinutes(value: string): number {
  const [hoursStr, minutesStr] = value.split(":");
  const hours = Number(hoursStr);
  const minutes = Number(minutesStr);
  if (!Number.isFinite(hours) || !Number.isFinite(minutes)) return 0;
  return hours * 60 + minutes;
}

export function minuteOfDayFromDate(date: Date): number {
  return date.getHours() * 60 + date.getMinutes();
}

/**
 * `QuietHours` suppression check for a given minute-of-day. Per the
 * generated type's doc comment: `start === end` disables the window
 * regardless of `enabled`, and `start > end` wraps past midnight
 * (overnight-spanning window) - both handled here in addition to the
 * `enabled` toggle itself.
 *
 * Shared between alerts (notification quiet hours) and settings/updates
 * ("Auto Update Allowed Hours") - both use the same `QuietHours` wire type
 * (`crates/uplink-proto/src/schedule.rs`, item 12-2), just for different
 * purposes.
 */
export function isQuietHoursActive(quietHours: QuietHours, minuteOfDay: number): boolean {
  if (!quietHours.enabled) return false;
  const start = quietHours.start_minute_of_day;
  const end = quietHours.end_minute_of_day;
  if (start === end) return false;
  if (start < end) return minuteOfDay >= start && minuteOfDay < end;
  return minuteOfDay >= start || minuteOfDay < end;
}
