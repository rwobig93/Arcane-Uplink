import { useState } from "react";

/** One buffered sample: a metric value at the time it was read/reported. */
export interface SparklinePoint {
  ts: number;
  value: number;
}

/** Keeps only points within `windowMs` of the *newest* point in `points` - relative to the
 * data's own timestamps rather than the wall clock, so this stays a pure function of its
 * arguments (`react-hooks/purity` forbids reading `Date.now()` during render). */
function evictOutsideWindow(points: SparklinePoint[], windowMs: number): SparklinePoint[] {
  if (points.length === 0) return points;
  const latest = Math.max(...points.map((point) => point.ts));
  const cutoff = latest - windowMs;
  return points.filter((point) => point.ts >= cutoff);
}

/** Merges `incoming` into `existing`, de-duplicating by timestamp (incoming wins), sorted ascending. */
function mergeByTimestamp(
  existing: SparklinePoint[],
  incoming: SparklinePoint[],
): SparklinePoint[] {
  const byTs = new Map<number, number>();
  for (const point of existing) byTs.set(point.ts, point.value);
  for (const point of incoming) byTs.set(point.ts, point.value);
  return [...byTs.entries()].map(([ts, value]) => ({ ts, value })).sort((a, b) => a.ts - b.ts);
}

/**
 * Rolling client-side buffer of a metric's recent `{ ts, value }` points, for
 * the overview HUD's small sparklines under each `Gauge` (plan step 4,
 * time-windowed per 6-9's decisions, 2026-09-18: fixed 5-minute window,
 * evicted by time rather than point count). `seed` lets a caller
 * (`useSeededSparkline`) back-fill the window from stored history once it
 * arrives - passing a new `seed` array merges it in, with any point already
 * in the buffer winning a same-timestamp collision (a live point is always
 * at least as fresh as a downsampled historical one). `point` carries its
 * own timestamp (from the source data, e.g. `ResourceSnapshot.ts_unix_ms`)
 * rather than this hook reading the wall clock itself, so it stays a pure
 * function of its arguments and can keep using React's "adjusting state
 * during rendering" pattern (comparing against the last-seen `point`/`seed`
 * reference) rather than an effect - appending a point never costs an extra
 * render pass. `point === null` (unknown/loading/degraded) is skipped
 * rather than pushing a fabricated point, so a gap never renders as a zero.
 */
export function useSparklineBuffer(
  point: SparklinePoint | null,
  windowMs: number,
  seed: SparklinePoint[] | null = null,
): SparklinePoint[] {
  const [lastPoint, setLastPoint] = useState(point);
  const [lastSeed, setLastSeed] = useState(seed);
  const [buffer, setBuffer] = useState<SparklinePoint[]>(point === null ? [] : [point]);

  if (seed !== lastSeed) {
    setLastSeed(seed);
    if (seed !== null) {
      setBuffer(evictOutsideWindow(mergeByTimestamp(seed, buffer), windowMs));
    }
  }

  if (point !== lastPoint) {
    setLastPoint(point);
    if (point !== null) {
      setBuffer(evictOutsideWindow(mergeByTimestamp(buffer, [point]), windowMs));
    }
  }

  return buffer;
}
