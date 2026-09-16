import { useMemo, useState } from "react";

import { EmptyState, ExportButtons, Panel } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { useInstallEvents } from "../hooks/useInstallEvents";
import { useReliabilityEvents } from "../hooks/useReliabilityEvents";
import { eventTimeRangeFor, type EventRangeId } from "../lib/eventRange";
import { groupTimelineByDay } from "../lib/timeline";
import { timelineExportTable } from "../lib/timelineExport";
import { RangePicker } from "./RangePicker";
import { ReliabilityToggle } from "./ReliabilityToggle";
import { Timeline } from "./Timeline";

type InstallsCapabilities = generated.installs.InstallsCapabilities;

export interface TimelinePanelProps {
  capabilities: InstallsCapabilities;
}

/**
 * Timeline tab: range picker, day-grouped events, the reliability/crash
 * overlay toggle (plan step 6, gated on `InstallsCapabilities.reliability_available`),
 * and CSV/JSON export respecting the visible date range (plan step 7).
 */
export function TimelinePanel({ capabilities }: TimelinePanelProps) {
  const [rangeId, setRangeId] = useState<EventRangeId>("7d");
  const range = useMemo(() => eventTimeRangeFor(rangeId), [rangeId]);

  const events = useInstallEvents(range);
  const [showReliability, setShowReliability] = useState(false);
  const reliabilityEnabled = capabilities.reliability_available && showReliability;
  const reliability = useReliabilityEvents(range, reliabilityEnabled);

  const days = useMemo(
    () => groupTimelineByDay(events.data ?? [], reliability.data ?? []),
    [events.data, reliability.data],
  );

  const exportTable = useMemo(() => timelineExportTable(events.data ?? []), [events.data]);

  return (
    <Panel title="Install timeline">
      <div className="au-installs__timeline-controls">
        <RangePicker value={rangeId} onChange={setRangeId} />
        <ReliabilityToggle
          available={capabilities.reliability_available}
          enabled={showReliability}
          onChange={setShowReliability}
        />
      </div>

      {events.data ? (
        <Timeline days={days} showReliability={reliabilityEnabled} />
      ) : (
        <EmptyState
          title={events.error ? "Failed to load install events" : "Loading install events..."}
          description={events.error?.kind}
        />
      )}

      <ExportButtons
        label="timeline"
        disabled={exportTable.rows.length === 0}
        onExportCsv={() => exportTable.download("installs-timeline", "csv")}
        onExportJson={() => exportTable.download("installs-timeline", "json")}
      />
    </Panel>
  );
}
