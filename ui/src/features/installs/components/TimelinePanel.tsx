import { useMemo, useState } from "react";

import { EmptyState, ExportButtons, Panel, RangePicker, Skeleton } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { useInstallEvents } from "../hooks/useInstallEvents";
import { useReliabilityEvents } from "../hooks/useReliabilityEvents";
import { bucketInstallEvents, bucketSizeFor } from "../lib/buckets";
import {
  EVENT_RANGE_IDS,
  EVENT_RANGE_LABELS,
  eventTimeRangeFor,
  type EventRangeId,
} from "../lib/eventRange";
import { groupTimelineByDay } from "../lib/timeline";
import { timelineExportTable } from "../lib/timelineExport";
import { ReliabilityToggle } from "./ReliabilityToggle";
import { Timeline } from "./Timeline";
import { TimelineChart, type TimeRangeSelection } from "./TimelineChart";

type InstallsCapabilities = generated.installs.InstallsCapabilities;
type InstallEvent = generated.installs.InstallEvent;
type ReliabilityEvent = generated.installs.ReliabilityEvent;

export interface TimelinePanelProps {
  capabilities: InstallsCapabilities;
}

function withinSelection<T extends { ts_unix_ms: number }>(
  items: T[],
  selection: TimeRangeSelection | null,
): T[] {
  if (!selection) return items;
  return items.filter(
    (item) =>
      item.ts_unix_ms >= selection.start_unix_ms && item.ts_unix_ms <= selection.end_unix_ms,
  );
}

/**
 * Timeline tab: range picker, the stacked-bar `TimelineChart` (plan
 * 6-12) with drag-select brushing that filters the day-grouped event list
 * below it, the reliability/crash overlay toggle (plan step 6, gated on
 * `InstallsCapabilities.reliability_available`) drawn as markers on the
 * chart as well as list rows, and CSV/JSON export respecting the visible
 * date range (plan step 7, unaffected by the brush - export always covers
 * the full range picker selection).
 */
export function TimelinePanel({ capabilities }: TimelinePanelProps) {
  const [rangeId, setRangeId] = useState<EventRangeId>("7d");
  const range = useMemo(() => eventTimeRangeFor(rangeId), [rangeId]);

  const events = useInstallEvents(range);
  const [showReliability, setShowReliability] = useState(false);
  const reliabilityEnabled = capabilities.reliability_available && showReliability;
  const reliability = useReliabilityEvents(range, reliabilityEnabled);

  const [selection, setSelection] = useState<TimeRangeSelection | null>(null);

  const allEvents: InstallEvent[] = useMemo(() => events.data ?? [], [events.data]);
  const allReliability: ReliabilityEvent[] = useMemo(
    () => reliability.data ?? [],
    [reliability.data],
  );

  const buckets = useMemo(
    () => bucketInstallEvents(allEvents, range.start_unix_ms, range.end_unix_ms),
    [allEvents, range.start_unix_ms, range.end_unix_ms],
  );
  const bucketSize = useMemo(
    () => bucketSizeFor(range.start_unix_ms, range.end_unix_ms),
    [range.start_unix_ms, range.end_unix_ms],
  );

  const days = useMemo(
    () =>
      groupTimelineByDay(
        withinSelection(allEvents, selection),
        withinSelection(allReliability, selection),
      ),
    [allEvents, allReliability, selection],
  );

  const exportTable = useMemo(() => timelineExportTable(allEvents), [allEvents]);

  return (
    <Panel title="Install timeline">
      <div className="au-installs__timeline-controls">
        <RangePicker
          ids={EVENT_RANGE_IDS}
          labels={EVENT_RANGE_LABELS}
          value={rangeId}
          onChange={setRangeId}
          ariaLabel="Timeline range"
        />
        <ReliabilityToggle
          available={capabilities.reliability_available}
          enabled={showReliability}
          onChange={setShowReliability}
        />
      </div>

      {events.data ? (
        <>
          <TimelineChart
            buckets={buckets}
            bucketSize={bucketSize}
            reliabilityEvents={allReliability}
            showReliability={reliabilityEnabled}
            onSelectionChange={setSelection}
          />
          <Timeline days={days} showReliability={reliabilityEnabled} />
        </>
      ) : events.error ? (
        <EmptyState title="Failed to load install events" description={events.error.kind} />
      ) : (
        <div className="au-installs__timeline-skeleton" aria-label="Loading install events">
          <Skeleton variant="chart" height={220} />
          <Skeleton variant="text" lines={2} />
          <Skeleton variant="text" lines={2} />
        </div>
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
