import { latestBlamedHop, latestPathChange } from "../lib/incidentEvents";
import { useIncidentLog } from "./useIncidentLog";

const BLAME_LOOKBACK_RANGE = "24h" as const;

/**
 * The most recently blamed hop and most recent `PathChanged` diff for a
 * target, derived from a fixed 24h incident lookback independent of the
 * incident log tab's own range picker - used to highlight the failing hop
 * and diff the path graph without re-deriving anything the engine didn't
 * already compute (plan caveat).
 */
export function useIncidentContext(targetId: string) {
  const { records } = useIncidentLog(targetId, BLAME_LOOKBACK_RANGE);
  return {
    blamedHop: latestBlamedHop(records, targetId),
    pathChange: latestPathChange(records, targetId),
  };
}
