import type { generated } from "../../../app/ipc/pillars";

type TimeRange = generated.query.TimeRange;

export const HISTORY_RANGE_IDS = ["5m", "1h", "24h", "7d", "30d"] as const;
export type HistoryRangeId = (typeof HISTORY_RANGE_IDS)[number];

const RANGE_MS: Record<HistoryRangeId, number> = {
  "5m": 5 * 60_000,
  "1h": 60 * 60_000,
  "24h": 24 * 60 * 60_000,
  "7d": 7 * 24 * 60 * 60_000,
  "30d": 30 * 24 * 60 * 60_000,
};

export const HISTORY_RANGE_LABELS: Record<HistoryRangeId, string> = {
  "5m": "5m",
  "1h": "1h",
  "24h": "24h",
  "7d": "7d",
  "30d": "30d",
};

/** `[start, end)` ending at `now` for the given range id. */
export function timeRangeFor(id: HistoryRangeId, now: number = Date.now()): TimeRange {
  return { start_unix_ms: now - RANGE_MS[id], end_unix_ms: now };
}
