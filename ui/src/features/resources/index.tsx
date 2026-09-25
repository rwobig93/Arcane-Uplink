import { EmptyState, Tabs } from "../../design";
import { LastUpdated } from "../../design/components/LastUpdated";
import { useProcessList } from "./hooks/useProcessList";
import { useResourceSnapshot } from "./hooks/useResourceSnapshot";
import { CpuHeatmap } from "./components/CpuHeatmap";
import { HistoryView } from "./components/HistoryView";
import { OverviewHud } from "./components/OverviewHud";
import { PressurePanel } from "./components/PressurePanel";
import { ProcessTable } from "./components/ProcessTable";
import { TemperaturesPanel } from "./components/TemperaturesPanel";
import "./resources.css";

/**
 * Resources feature (`temp/todo/3-1-resources-dashboard-ui.md`): overview
 * HUD, detail history charts, per-core heatmap, read-only process table,
 * temps/fans panel and Linux-only PSI pressure panel, all backed by the
 * `resources` pillar's 1s live subscription and range-queried rollups.
 */
export default function ResourcesPage() {
  const live = useResourceSnapshot();
  const processes = useProcessList("Cpu", 200);
  const capabilities = live.data?.capabilities ?? null;

  return (
    <section className="au-resources">
      <div className="au-resources__header">
        <h1>Resources</h1>
        <LastUpdated
          receivedAtMs={live.receivedAtMs}
          serverTimestampMs={live.data?.ts_unix_ms ?? null}
        />
      </div>

      <Tabs
        items={[
          {
            id: "overview",
            label: "Overview",
            content: live.data ? (
              <>
                <OverviewHud snapshot={live.data} />
                <CpuHeatmap perCorePct={live.data.cpu.per_core_pct} />
              </>
            ) : (
              <EmptyState
                title={live.degraded ? "Live data unavailable" : "Loading live data..."}
                description={live.degraded?.reason ?? live.error?.kind}
              />
            ),
          },
          { id: "history", label: "History", content: <HistoryView /> },
          {
            id: "processes",
            label: "Processes",
            content: processes.data ? (
              <ProcessTable processes={processes.data} />
            ) : (
              <EmptyState
                title={processes.degraded ? "Process list unavailable" : "Loading processes..."}
                description={processes.degraded?.reason ?? processes.error?.kind}
              />
            ),
          },
          {
            id: "temperatures",
            label: "Temperatures",
            content: capabilities ? (
              <TemperaturesPanel
                temperatures={live.data?.temperatures ?? []}
                gpus={live.data?.gpus ?? []}
                capabilities={capabilities}
              />
            ) : (
              <EmptyState title="Loading capabilities..." />
            ),
          },
          // PSI is Linux-only; feature-detected via `pressure_available`
          // rather than an OS check (plan Corrections), and omitted
          // entirely (not shown disabled) on platforms without it.
          ...(capabilities?.pressure_available
            ? [
                {
                  id: "pressure",
                  label: "Pressure",
                  content: <PressurePanel pressure={live.data?.pressure ?? null} />,
                },
              ]
            : []),
        ]}
      />
    </section>
  );
}
