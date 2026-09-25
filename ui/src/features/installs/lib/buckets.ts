import type { generated } from "../../../app/ipc/pillars";

type InstallEvent = generated.installs.InstallEvent;

export type BucketSize = "hour" | "day";

const HOUR_MS = 60 * 60_000;
const HOURLY_THRESHOLD_MS = 48 * HOUR_MS;

/**
 * Hourly buckets for ranges of 48h or less, daily buckets otherwise (plan
 * decision, 2026-09-18) - the `TimelineChart` x-axis picks whichever keeps
 * the bar count readable without hiding short-range detail.
 */
export function bucketSizeFor(startMs: number, endMs: number): BucketSize {
  return endMs - startMs <= HOURLY_THRESHOLD_MS ? "hour" : "day";
}

/**
 * Local-time start of the hour/day containing `ts` (mirrors `lib/timeline.ts`'s
 * local calendar-day grouping). Exported so `TimelineChart.tsx` can snap a
 * drag-selection's raw pixel-derived timestamps to real bucket boundaries
 * instead of duplicating this calendar arithmetic (14-12 brush fix).
 */
export function bucketStart(ts: number, size: BucketSize): number {
  const date = new Date(ts);
  return size === "hour"
    ? new Date(date.getFullYear(), date.getMonth(), date.getDate(), date.getHours()).getTime()
    : new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
}

/** Local-time start of the next hour/day after `ts` - uses `Date` field arithmetic (not a fixed millisecond step) so DST transitions don't skip or duplicate a bucket. */
export function nextBucketStart(ts: number, size: BucketSize): number {
  const date = new Date(ts);
  return size === "hour"
    ? new Date(date.getFullYear(), date.getMonth(), date.getDate(), date.getHours() + 1).getTime()
    : new Date(date.getFullYear(), date.getMonth(), date.getDate() + 1).getTime();
}

export interface InstallBucket {
  /** Bucket start (local time, inclusive). */
  start_unix_ms: number;
  installed: number;
  updated: number;
  uninstalled: number;
  failed: number;
}

/**
 * Buckets install events by hour or day (`bucketSizeFor`) across
 * `[startMs, endMs]`, counting each `InstallEventKind` into its own field
 * for the stacked-bar `TimelineChart` (plan step 1). Always returns one
 * bucket per interval spanning the full range, even when empty, so the
 * chart's x-axis stays evenly spaced instead of only showing buckets that
 * happen to have events.
 */
export function bucketInstallEvents(
  events: InstallEvent[],
  startMs: number,
  endMs: number,
): InstallBucket[] {
  if (endMs < startMs) return [];

  const size = bucketSizeFor(startMs, endMs);
  const buckets = new Map<number, InstallBucket>();

  let cursor = bucketStart(startMs, size);
  const lastStart = bucketStart(endMs, size);
  while (cursor <= lastStart) {
    buckets.set(cursor, {
      start_unix_ms: cursor,
      installed: 0,
      updated: 0,
      uninstalled: 0,
      failed: 0,
    });
    cursor = nextBucketStart(cursor, size);
  }

  for (const event of events) {
    const bucket = buckets.get(bucketStart(event.ts_unix_ms, size));
    if (!bucket) continue;
    if (event.kind === "Installed") bucket.installed += 1;
    else if (event.kind === "Uninstalled") bucket.uninstalled += 1;
    else if (typeof event.kind === "object" && "Updated" in event.kind) bucket.updated += 1;
    else bucket.failed += 1;
  }

  return Array.from(buckets.values()).sort((a, b) => a.start_unix_ms - b.start_unix_ms);
}
