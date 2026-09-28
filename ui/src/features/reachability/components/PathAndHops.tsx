import { lazy, Suspense } from "react";

import { EmptyState, Panel } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { useIncidentContext } from "../hooks/useIncidentContext";
import { useLatestRun } from "../hooks/useLatestRun";
import { useRollingHops } from "../hooks/useRollingHops";
import { HopTable } from "./HopTable";

type ProbeRun = generated.reachability.ProbeRun;

// xyflow (`@xyflow/react`) is this feature's only added dependency and only
// matters once this tab is open, so it's code-split, mirroring the network
// feature's `NetworkMap` pattern for its largest dependency.
const PathGraph = lazy(() => import("./PathGraph").then((m) => ({ default: m.PathGraph })));

export interface PathAndHopsProps {
  targetId: string | null;
  targetLabel: string;
  /** Target's already-known last run (item 20-10), shown before the live
   * subscription's first event so this tab isn't blank on first visit. */
  seedRun?: ProbeRun | null;
}

/** Live mtr-style hop table + interactive path graph for one target (plan steps 5-8). */
export function PathAndHops({ targetId, targetLabel, seedRun = null }: PathAndHopsProps) {
  if (targetId === null) {
    return (
      <Panel title="Path & hops">
        <EmptyState title="Select a target to see its live hop table and path graph" />
      </Panel>
    );
  }
  return <PathAndHopsForTarget targetId={targetId} targetLabel={targetLabel} seedRun={seedRun} />;
}

function PathAndHopsForTarget({
  targetId,
  targetLabel,
  seedRun,
}: {
  targetId: string;
  targetLabel: string;
  seedRun: ProbeRun | null;
}) {
  const run = useLatestRun(targetId, seedRun);
  const rollingHops = useRollingHops(targetId, run.data);
  const { blamedHop, pathChange } = useIncidentContext(targetId);
  const hops = rollingHops.data ?? [];

  if (run.degraded) {
    return (
      <Panel title={`Path & hops - ${targetLabel}`}>
        <EmptyState title="Requires the agent" description={run.degraded.reason} />
      </Panel>
    );
  }

  return (
    <Panel title={`Path & hops - ${targetLabel}`}>
      {hops.length === 0 ? (
        <EmptyState
          title={run.loading || rollingHops.loading ? "Loading..." : "No trace data yet"}
        />
      ) : (
        <>
          <HopTable
            hops={hops}
            blamedTtl={blamedHop?.ttl ?? null}
            blamedAddress={blamedHop?.address ?? null}
          />
          <Suspense fallback={<EmptyState title="Loading path graph..." />}>
            <PathGraph hops={hops} blamedHop={blamedHop} pathChange={pathChange} />
          </Suspense>
        </>
      )}
    </Panel>
  );
}
