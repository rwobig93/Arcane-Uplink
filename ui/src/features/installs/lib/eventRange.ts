import type { generated } from "../../../app/ipc/pillars";

type TimeRange = generated.query.TimeRange;

/**
 * Standard range-picker ids for the timeline's event query, implemented
 * locally per 3-3's precedent ("implementing the same pixel-width-based
 * point-count logic locally if not yet available") - this feature has no
 * shared range-picker module to import from.
 */
export const EVENT_RANGE_IDS = ["5m", "1h", "24h", "7d", "30d"] as const;
export type EventRangeId = (typeof EVENT_RANGE_IDS)[number];

const RANGE_MS: Record<EventRangeId, number> = {
  "5m": 5 * 60_000,
  "1h": 60 * 60_000,
  "24h": 24 * 60 * 60_000,
  "7d": 7 * 24 * 60 * 60_000,
  "30d": 30 * 24 * 60 * 60_000,
};

export const EVENT_RANGE_LABELS: Record<EventRangeId, string> = {
  "5m": "5m",
  "1h": "1h",
  "24h": "24h",
  "7d": "7d",
  "30d": "30d",
};

/** `[start, end)` ending at `now` for the given range id. */
export function eventTimeRangeFor(id: EventRangeId, now: number = Date.now()): TimeRange {
  return { start_unix_ms: now - RANGE_MS[id], end_unix_ms: now };
}
