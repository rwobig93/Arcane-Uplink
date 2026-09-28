import { useEffect, useRef, useState } from "react";
import type uPlot from "uplot";

import {
  Combobox,
  EmptyState,
  ExportButtons,
  Panel,
  RangePicker,
  TimeSeries,
} from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { useLatencyHistory } from "../hooks/useLatencyHistory";
import { useRunsHistory } from "../hooks/useRunsHistory";
import { timeSeriesTable } from "../lib/export";
import {
  hopLatencyHistoryFromRuns,
  hopLossHistoryFromRuns,
  lossHistoryFromRuns,
} from "../lib/runsHistory";
import { HISTORY_RANGE_IDS, HISTORY_RANGE_LABELS, type HistoryRangeId } from "../lib/timeRanges";

type TargetStatus = generated.reachability.TargetStatus;

export interface HistoryPanelProps {
  targets: TargetStatus[];
  /** Shared with the Status tab - `null` when nothing has been picked there yet. */
  selectedTargetId: string | null;
  onSelectTarget: (targetId: string) => void;
}

function toAlignedData(points: { ts_unix_ms: number; value: number }[]): uPlot.AlignedData {
  return [points.map((p) => p.ts_unix_ms / 1000), points.map((p) => p.value)];
}

/**
 * Per-target and per-hop latency/loss history (plan step 9): the overall
 * RTT series comes from `ReadCommand::LatencyHistory` (server-downsampled);
 * loss % and per-hop series are reshaped from `ReadCommand::Runs` since
 * there is no dedicated history read command for them (see
 * `lib/runsHistory.ts`).
 *
 * Item 20-10: owns its own target selector (defaulting to the first target
 * when `selectedTargetId` is `null`, exactly like the Status/Path & hops
 * tabs) so switching targets doesn't require a trip back to Status.
 */
export function HistoryPanel({ targets, selectedTargetId, onSelectTarget }: HistoryPanelProps) {
  const selected = targets.find((t) => t.target.id === selectedTargetId) ?? targets[0] ?? null;

  const [range, setRange] = useState<HistoryRangeId>("1h");
  const [selectedHopKey, setSelectedHopKey] = useState<string>("");
  const hostRef = useRef<HTMLDivElement | null>(null);
  const [width, setWidth] = useState(0);

  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    setWidth(host.clientWidth);
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(([entry]) => setWidth(entry.contentRect.width));
    ro.observe(host);
    return () => ro.disconnect();
  }, []);

  const targetId = selected?.target.id ?? "";
  const targetLabel = selected?.target.name ?? "";
  const latestHops = selected?.last_run?.hops ?? [];

  // Hooks run unconditionally (an empty `targetId` only happens when
  // `targets` itself is empty, below) - the "no targets" state is handled
  // entirely in the render output, never by skipping a hook call.
  const latency = useLatencyHistory(targetId, range, width);
  const runs = useRunsHistory(targetId, range);

  const lossPoints = runs.data ? lossHistoryFromRuns(runs.data) : [];
  const selectedHop =
    latestHops.find((h) => `${h.ttl}:${h.address ?? "none"}` === selectedHopKey) ?? null;
  const hopLatencyPoints =
    runs.data && selectedHop
      ? hopLatencyHistoryFromRuns(runs.data, selectedHop.ttl, selectedHop.address)
      : [];
  const hopLossPoints =
    runs.data && selectedHop
      ? hopLossHistoryFromRuns(runs.data, selectedHop.ttl, selectedHop.address)
      : [];

  const overallEmpty = latency.loading || latency.degraded !== null || latency.error !== null;
  const runsEmpty = runs.loading || runs.degraded !== null || runs.error !== null;

  // Exported as one table joined on timestamp; a series missing a sample at a
  // timestamp exports an empty cell rather than a zero.
  const historyTable = () =>
    timeSeriesTable([
      { label: "rtt_ms", points: latency.data ?? [] },
      { label: "loss_pct", points: lossPoints },
    ]);
  const historyEmpty = (latency.data ?? []).length === 0 && lossPoints.length === 0;

  if (!selected) {
    return (
      <Panel title="History">
        <EmptyState
          title="No targets configured"
          description="Add a target on the Targets tab to see its history"
        />
      </Panel>
    );
  }

  return (
    <Panel
      title={`History - ${targetLabel}`}
      footer={
        <>
          <RangePicker
            ids={HISTORY_RANGE_IDS}
            labels={HISTORY_RANGE_LABELS}
            value={range}
            onChange={setRange}
            ariaLabel="History range"
          />
          <ExportButtons
            label="history"
            disabled={historyEmpty}
            onExportCsv={() => historyTable().download(`reachability-history-${targetId}`, "csv")}
            onExportJson={() => historyTable().download(`reachability-history-${targetId}`, "json")}
          />
        </>
      }
    >
      <div className="au-reachability__history-target">
        <label htmlFor="reachability-history-target">Target</label>
        <Combobox
          id="reachability-history-target"
          ariaLabel="History target"
          options={targets.map((t) => ({ value: t.target.id, label: t.target.name }))}
          value={targetId}
          onChange={onSelectTarget}
        />
      </div>

      <div ref={hostRef}>
        <h3>Round-trip latency</h3>
        <TimeSeries
          data={latency.data ? toAlignedData(latency.data) : [[], []]}
          series={[{ label: "RTT (ms)" }]}
          showLegend
          empty={overallEmpty}
          emptyMessage={
            latency.degraded?.reason ?? (latency.error ? "History unavailable" : "Loading...")
          }
        />

        <h3>Packet loss</h3>
        <TimeSeries
          data={runs.data ? toAlignedData(lossPoints) : [[], []]}
          series={[{ label: "Loss %" }]}
          empty={runsEmpty}
          emptyMessage={
            runs.degraded?.reason ?? (runs.error ? "History unavailable" : "Loading...")
          }
        />

        {latestHops.length > 0 && (
          <div className="au-reachability__hop-select">
            <label htmlFor="reachability-hop-select">Per-hop history</label>
            <select
              id="reachability-hop-select"
              value={selectedHopKey}
              onChange={(e) => setSelectedHopKey(e.target.value)}
            >
              <option value="">Select a hop...</option>
              {latestHops.map((hop) => (
                <option
                  key={`${hop.ttl}:${hop.address ?? "none"}`}
                  value={`${hop.ttl}:${hop.address ?? "none"}`}
                >
                  Hop {hop.ttl} - {hop.address ?? "unknown"}
                </option>
              ))}
            </select>
          </div>
        )}

        {selectedHop ? (
          <>
            <h3>Hop {selectedHop.ttl} latency</h3>
            <TimeSeries
              data={toAlignedData(hopLatencyPoints)}
              series={[{ label: "RTT (ms)" }]}
              empty={hopLatencyPoints.length === 0}
              emptyMessage="No data for this hop in range"
            />
            <h3>Hop {selectedHop.ttl} loss</h3>
            <TimeSeries
              data={toAlignedData(hopLossPoints)}
              series={[{ label: "Loss %" }]}
              empty={hopLossPoints.length === 0}
              emptyMessage="No data for this hop in range"
            />
          </>
        ) : (
          latestHops.length === 0 && <EmptyState title="No hop data yet to chart per-hop history" />
        )}
      </div>
    </Panel>
  );
}
