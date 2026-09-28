import { useEffect, useMemo } from "react";

import {
  usePillarQuery,
  type UsePillarQueryResult,
  type generated,
} from "../../../app/ipc/pillars";
import { pickResponse, reachabilityCommands } from "../api/reachabilityClient";

type HopStat = generated.reachability.HopStat;
type ProbeRun = generated.reachability.ProbeRun;

/**
 * Rolling per-hop loss/latency stats for one target (item 2-11), read via
 * `ReadCommand::RollingHops` so the hop table and path graph show the
 * analyzer's window of recent traced runs rather than only the latest one -
 * a single noisy run no longer dominates the display.
 *
 * `latestRun` (the same value `useLatestRun` returns, live or seeded)
 * doubles as a refetch trigger: whenever a new run completes, its rolling
 * stats have just changed too, so this refetches without polling. It is
 * also the fallback - a target with no traced run in the window yet (new
 * target, or one whose window has not accumulated) renders `latestRun`'s
 * own hops instead of an empty table.
 */
export function useRollingHops(
  targetId: string,
  latestRun: ProbeRun | null,
): UsePillarQueryResult<HopStat[]> {
  const command = useMemo(() => reachabilityCommands.rollingHops(targetId), [targetId]);
  const result = usePillarQuery("reachability", command);
  const { refetch } = result;

  useEffect(() => {
    if (latestRun) void refetch();
  }, [latestRun, refetch]);

  const rolling = pickResponse<HopStat[]>(result.data, "RollingHops") ?? [];
  return {
    ...result,
    data: rolling.length > 0 ? rolling : (latestRun?.hops ?? null),
  };
}
