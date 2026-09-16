import { useState } from "react";

import { Badge, EmptyState, Tabs } from "../../design";
import { useReachabilityCapabilities } from "./hooks/useReachabilityCapabilities";
import { useTargets } from "./hooks/useTargets";
import { HistoryPanel } from "./components/HistoryPanel";
import { IncidentsTab } from "./components/IncidentsTab";
import { PathAndHops } from "./components/PathAndHops";
import { StatusBoard } from "./components/StatusBoard";
import { TargetManager } from "./components/TargetManager";
import "./reachability.css";

/**
 * Reachability feature (`temp/todo/3-4-reachability-ui.md`): target
 * manager, status board, mtr-style live hop table, interactive path graph,
 * per-target/per-hop history, and an incident log with the server-built
 * summary text.
 */
export default function ReachabilityPage() {
  const capabilities = useReachabilityCapabilities();
  const targetsQuery = useTargets();
  const [selectedTargetId, setSelectedTargetId] = useState<string | null>(null);

  const targets = targetsQuery.data ?? [];
  const selected = targets.find((t) => t.target.id === selectedTargetId) ?? targets[0] ?? null;
  const probeModesAvailable = capabilities.data?.probe_modes_available ?? null;

  return (
    <section className="au-reachability">
      <h1>Reachability</h1>

      {capabilities.data?.mode === "Degraded" && (
        <div className="au-reachability__capability-banner">
          <Badge tone="warning">
            ICMP only
            {capabilities.data.degraded_reason ? ` - ${capabilities.data.degraded_reason}` : ""}
          </Badge>
        </div>
      )}

      <Tabs
        items={[
          {
            id: "status",
            label: "Status",
            content: targetsQuery.degraded ? (
              <EmptyState
                title="Reachability requires the agent"
                description={targetsQuery.degraded.reason}
              />
            ) : (
              <StatusBoard
                targets={targets}
                probeModesAvailable={probeModesAvailable}
                selectedTargetId={selected?.target.id ?? null}
                onSelect={setSelectedTargetId}
              />
            ),
          },
          { id: "targets", label: "Targets", content: <TargetManager /> },
          {
            id: "path-hops",
            label: "Path & hops",
            content: (
              <PathAndHops
                targetId={selected?.target.id ?? null}
                targetLabel={selected?.target.name ?? ""}
              />
            ),
          },
          {
            id: "history",
            label: "History",
            content: selected ? (
              <HistoryPanel
                targetId={selected.target.id}
                targetLabel={selected.target.name}
                latestHops={selected.last_run?.hops ?? []}
              />
            ) : (
              <EmptyState title="Select a target on the Status tab to see its history" />
            ),
          },
          {
            id: "incidents",
            label: "Incidents",
            // All targets, not just the one selected above - a global incident feed.
            content: <IncidentsTab targetId={null} />,
          },
        ]}
      />
    </section>
  );
}
