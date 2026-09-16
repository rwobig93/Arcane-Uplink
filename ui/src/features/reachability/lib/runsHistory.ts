import type { generated } from "../../../app/ipc/pillars";

type ProbeRun = generated.reachability.ProbeRun;
type SeriesPoint = generated.query.SeriesPoint;

/**
 * Per-target loss % history (plan step 9). There is no dedicated
 * `LossHistory` read command (only `LatencyHistory`, see
 * `temp/finished/2-13-phase3-backend-gaps.md`'s API table), so this reshapes
 * the `Runs` history the engine already persists - runs are ordered oldest
 * first and every point comes from an actual completed run, never a
 * fabricated/zero-filled gap.
 */
export function lossHistoryFromRuns(runs: ProbeRun[]): SeriesPoint[] {
  return [...runs]
    .sort((a, b) => a.started_unix_ms - b.started_unix_ms)
    .map((run) => ({ ts_unix_ms: run.started_unix_ms, value: run.ping.loss_pct }));
}

/**
 * Per-hop latency history (plan step 9: "per-hop... history charts"): for a
 * given ttl/address, the average RTT recorded for that hop in each run that
 * observed it. Runs where the hop didn't reply are skipped rather than
 * charted as `0`, per the "unknown values never render as 0" rule.
 */
export function hopLatencyHistoryFromRuns(
  runs: ProbeRun[],
  ttl: number,
  address: string | null,
): SeriesPoint[] {
  const points: SeriesPoint[] = [];
  for (const run of [...runs].sort((a, b) => a.started_unix_ms - b.started_unix_ms)) {
    const hop = run.hops.find((h) => h.ttl === ttl && h.address === address);
    if (!hop || hop.rtt_avg_ms === null) continue;
    points.push({ ts_unix_ms: run.started_unix_ms, value: hop.rtt_avg_ms });
  }
  return points;
}

/** Per-hop loss % history, same shape/rules as `hopLatencyHistoryFromRuns`. */
export function hopLossHistoryFromRuns(
  runs: ProbeRun[],
  ttl: number,
  address: string | null,
): SeriesPoint[] {
  const points: SeriesPoint[] = [];
  for (const run of [...runs].sort((a, b) => a.started_unix_ms - b.started_unix_ms)) {
    const hop = run.hops.find((h) => h.ttl === ttl && h.address === address);
    if (!hop) continue;
    points.push({ ts_unix_ms: run.started_unix_ms, value: hop.loss_pct });
  }
  return points;
}
