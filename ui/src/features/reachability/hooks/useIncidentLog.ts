import { useEffect, useRef, useState } from "react";

import { usePillarQuery, usePillarSubscription, type generated } from "../../../app/ipc/pillars";
import { pickResponse, reachabilityCommands, reachabilityTopics } from "../api/reachabilityClient";
import { eventRecordKey, liveIncidentRecord, mergeEventRecords } from "../lib/incidentEvents";
import { timeRangeFor, type HistoryRangeId } from "../lib/timeRanges";

type ReachabilityEventRecord = generated.reachability.ReachabilityEventRecord;

export interface IncidentLogResult {
  records: ReachabilityEventRecord[];
  loading: boolean;
  degradedReason: string | null;
}

const HISTORY_LIMIT = 200;

function targetIdOf(record: ReachabilityEventRecord): string {
  return (Object.values(record.event)[0] as { target_id: string }).target_id;
}

/**
 * Incident log data source (plan step 10, Corrections): loads history via
 * `ReadCommand::Events` and appends live ones from the `Events` topic.
 *
 * Both carry the server-built `summary` text - the live topic streams
 * `Event::Incident`, which is the persisted record itself - so nothing here
 * formats incident text ("do not write a client-side formatter") and a live
 * event no longer costs a history refetch round-trip. Appends are deduped
 * by `eventRecordKey` on the way in and merged through `mergeEventRecords`
 * on the way out, so an incident that later appears in a refetched history
 * page is never listed twice. Only the legacy summary-less `Reachability`
 * payload still triggers a refetch, since it has no text to render.
 *
 * The topic is unfiltered, so appended records are filtered to `targetId`
 * the way the server filters the history query. Agent-only per the plan's
 * Corrections.
 */
export function useIncidentLog(
  targetId: string | null,
  rangeId: HistoryRangeId,
): IncidentLogResult {
  const historyQuery = usePillarQuery(
    "reachability",
    reachabilityCommands.events(targetId, { range: timeRangeFor(rangeId), limit: HISTORY_LIMIT }),
  );
  const history = pickResponse<ReachabilityEventRecord[]>(historyQuery.data, "Events") ?? [];

  const live = usePillarSubscription("reachability", reachabilityTopics.events());
  const { refetch } = historyQuery;

  const [appended, setAppended] = useState<ReachabilityEventRecord[]>([]);
  const seenKeys = useRef(new Set<string>());
  const queryKey = `${targetId ?? "*"}:${rangeId}`;
  const activeQuery = useRef(queryKey);

  useEffect(() => {
    // A different target/range is a different query; incidents appended to
    // the previous one do not belong to it.
    if (activeQuery.current !== queryKey) {
      activeQuery.current = queryKey;
      seenKeys.current = new Set();
      setAppended([]);
      return;
    }
    const message = live.data;
    if (!message) return;
    const record = liveIncidentRecord(message);
    if (!record) {
      // Legacy payload with no summary to render - fall back to a refetch.
      void refetch();
      return;
    }
    if (targetId !== null && targetIdOf(record) !== targetId) return;
    const key = eventRecordKey(record);
    if (seenKeys.current.has(key)) return;
    seenKeys.current.add(key);
    setAppended((previous) => mergeEventRecords(previous, [record]));
  }, [live.data, refetch, targetId, queryKey]);

  return {
    records: mergeEventRecords(history, appended),
    loading: historyQuery.loading,
    degradedReason: historyQuery.degraded?.reason ?? live.degraded?.reason ?? null,
  };
}
