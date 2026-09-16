import type { generated } from "../../../app/ipc/pillars";

type InstallEvent = generated.installs.InstallEvent;
type ReliabilityEvent = generated.installs.ReliabilityEvent;
type InstallEventKind = generated.installs.InstallEventKind;

export interface VersionDiff {
  from: string;
  to: string;
}

/** `old -> new` diff for an `Updated` event, or `null` for every other kind. */
export function versionDiffFor(event: InstallEvent): VersionDiff | null {
  if (typeof event.kind !== "object" || !("Updated" in event.kind)) return null;
  return {
    from: event.kind.Updated.from_version ?? "unknown",
    to: event.package.version ?? "unknown",
  };
}

/** Short label for an `InstallEventKind`, independent of its payload. */
export function eventKindLabel(kind: InstallEventKind): string {
  if (kind === "Installed") return "Installed";
  if (kind === "Uninstalled") return "Uninstalled";
  if ("Updated" in kind) return "Updated";
  return "Failed";
}

export interface TimelineDayGroup {
  /** `YYYY-MM-DD` in the local timezone. */
  dateKey: string;
  label: string;
  events: InstallEvent[];
  reliabilityEvents: ReliabilityEvent[];
}

function toDateKey(ts: number): string {
  const date = new Date(ts);
  const year = date.getFullYear();
  const month = String(date.getMonth() + 1).padStart(2, "0");
  const day = String(date.getDate()).padStart(2, "0");
  return `${year}-${month}-${day}`;
}

function formatDayLabel(dateKey: string): string {
  const [year, month, day] = dateKey.split("-").map(Number);
  return new Date(year, month - 1, day).toLocaleDateString(undefined, {
    year: "numeric",
    month: "long",
    day: "numeric",
  });
}

/**
 * Groups install events by calendar day (plan step 4), newest day first,
 * newest event first within a day, and merges in reliability/crash events
 * (plan step 6) landing on the same day so the overlay can be toggled
 * without re-querying. `reliabilityEvents` is always populated here; the
 * `Timeline` component decides whether to render it based on the overlay
 * toggle and `InstallsCapabilities.reliability_available`.
 */
export function groupTimelineByDay(
  events: InstallEvent[],
  reliabilityEvents: ReliabilityEvent[],
): TimelineDayGroup[] {
  const groups = new Map<string, TimelineDayGroup>();

  const groupFor = (dateKey: string): TimelineDayGroup => {
    const existing = groups.get(dateKey);
    if (existing) return existing;
    const created: TimelineDayGroup = {
      dateKey,
      label: formatDayLabel(dateKey),
      events: [],
      reliabilityEvents: [],
    };
    groups.set(dateKey, created);
    return created;
  };

  for (const event of events) {
    groupFor(toDateKey(event.ts_unix_ms)).events.push(event);
  }
  for (const event of reliabilityEvents) {
    groupFor(toDateKey(event.ts_unix_ms)).reliabilityEvents.push(event);
  }

  return Array.from(groups.values())
    .sort((a, b) => b.dateKey.localeCompare(a.dateKey))
    .map((group) => ({
      ...group,
      events: group.events.slice().sort((a, b) => b.ts_unix_ms - a.ts_unix_ms),
      reliabilityEvents: group.reliabilityEvents
        .slice()
        .sort((a, b) => b.ts_unix_ms - a.ts_unix_ms),
    }));
}
