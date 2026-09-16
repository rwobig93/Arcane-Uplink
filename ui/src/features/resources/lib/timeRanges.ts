import type { generated } from "../../../app/ipc/pillars";

type TimeRange = generated.query.TimeRange;

/**
 * Range picker ids (plan step 5: "5m/1h/24h/7d/30d/1y"). Each maps to one of
 * `uplink-store`'s three rollup tiers (raw 1s/24h, 1m/30d, 1h/1y - per this
 * item's plan Context) so `maxPointsForRange` can cap point requests at what
 * the tier could ever contain.
 */
export const HISTORY_RANGE_IDS = ["5m", "1h", "24h", "7d", "30d", "1y"] as const;
export type HistoryRangeId = (typeof HISTORY_RANGE_IDS)[number];

const RANGE_MS: Record<HistoryRangeId, number> = {
  "5m": 5 * 60_000,
  "1h": 60 * 60_000,
  "24h": 24 * 60 * 60_000,
  "7d": 7 * 24 * 60 * 60_000,
  "30d": 30 * 24 * 60 * 60_000,
  "1y": 365 * 24 * 60 * 60_000,
};

export const HISTORY_RANGE_LABELS: Record<HistoryRangeId, string> = {
  "5m": "5m",
  "1h": "1h",
  "24h": "24h",
  "7d": "7d",
  "30d": "30d",
  "1y": "1y",
};

/** Sample interval of the rollup tier `uplink-store` serves for this range. */
const RANGE_SAMPLE_INTERVAL_MS: Record<HistoryRangeId, number> = {
  "5m": 1_000,
  "1h": 1_000,
  "24h": 1_000,
  "7d": 60_000,
  "30d": 60_000,
  "1y": 3_600_000,
};

/** `[start, end)` ending at `now` for the given range id. */
export function timeRangeFor(id: HistoryRangeId, now: number = Date.now()): TimeRange {
  return { start_unix_ms: now - RANGE_MS[id], end_unix_ms: now };
}

/**
 * Ceiling on point count for a range: how many samples its rollup tier
 * could ever produce, independent of the requesting chart's pixel width -
 * a 5m chart never asks for more than 300 points even on a very wide
 * monitor, since 5 minutes of 1s samples can never contain more than that.
 */
export function maxPointsForRange(id: HistoryRangeId): number {
  return Math.ceil(RANGE_MS[id] / RANGE_SAMPLE_INTERVAL_MS[id]);
}
