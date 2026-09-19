import { useState } from "react";
import { create } from "zustand";

import { Disclosure, EmptyState } from "../../../design";
import { useSeriesList } from "../hooks/useSeriesList";
import { groupSeries, type SeriesGroup, type SeriesSubgroup } from "../lib/seriesGroups";
import { seriesKeyId, seriesLabel } from "../lib/seriesLabels";
import type { HistoryRangeId } from "../lib/timeRanges";
import { MetricHistoryChart } from "./MetricHistoryChart";
import { RangePicker } from "./RangePicker";

interface HistoryGroupsState {
  /** Per group/sub-group id open state, overriding each group's default -
   * kept in a module-level store (not `localStorage`-persisted) so it
   * survives switching Resources tabs away from and back to History for the
   * rest of the session, per the plan's step 3. */
  openOverrides: Record<string, boolean>;
  setOpen: (id: string, open: boolean) => void;
}

const useHistoryGroupsStore = create<HistoryGroupsState>((set) => ({
  openOverrides: {},
  setOpen: (id, open) => set((s) => ({ openOverrides: { ...s.openOverrides, [id]: open } })),
}));

/**
 * Detail view (plan step 5, grouped per `temp/finished/6-10-resources-history-grouping.md`):
 * one shared range picker driving every per-metric `TimeSeries` chart,
 * grouped by metric prefix (CPU, Memory, Disk, Network, GPU, Pressure,
 * Sensors) so per-core CPU charts no longer take over the page - the CPU
 * group's per-core series live in a nested `Disclosure` that starts
 * collapsed. Per the plan's Corrections (2026-09-15), the fallback marks
 * `ListSeries` `degraded { reason }` - shown here instead of an empty chart
 * grid.
 */
export function HistoryView() {
  const [range, setRange] = useState<HistoryRangeId>("1h");
  const { data: series, loading, degraded, error } = useSeriesList();

  if (degraded) {
    return <EmptyState title="History unavailable" description={degraded.reason} />;
  }
  if (error) {
    return <EmptyState title="History unavailable" description={error.kind} />;
  }

  const groups = series ? groupSeries(series) : [];

  return (
    <div className="au-resources__history">
      <RangePicker value={range} onChange={setRange} />
      {loading ? (
        <EmptyState title="Loading available metrics..." />
      ) : groups.length === 0 ? (
        <EmptyState title="No metrics reported yet" />
      ) : (
        <div className="au-resources__history-groups">
          {groups.map((group) => (
            <HistoryGroupSection key={group.id} group={group} range={range} />
          ))}
        </div>
      )}
    </div>
  );
}

function HistoryGroupSection({ group, range }: { group: SeriesGroup; range: HistoryRangeId }) {
  const open = useHistoryGroupsStore((s) => s.openOverrides[group.id] ?? true);
  const setOpen = useHistoryGroupsStore((s) => s.setOpen);

  return (
    <Disclosure title={group.title} open={open} onToggle={(next) => setOpen(group.id, next)}>
      {group.series.length > 0 && (
        <div className="au-resources__history-grid">
          {group.series.map((descriptor) => (
            <MetricHistoryChart
              key={seriesKeyId(descriptor.key)}
              title={seriesLabel(descriptor.key)}
              seriesKey={descriptor.key}
              unit={descriptor.unit}
              range={range}
            />
          ))}
        </div>
      )}
      {group.subgroup && <HistorySubgroupSection subgroup={group.subgroup} range={range} />}
    </Disclosure>
  );
}

function HistorySubgroupSection({
  subgroup,
  range,
}: {
  subgroup: SeriesSubgroup;
  range: HistoryRangeId;
}) {
  const open = useHistoryGroupsStore((s) => s.openOverrides[subgroup.id] ?? subgroup.defaultOpen);
  const setOpen = useHistoryGroupsStore((s) => s.setOpen);

  return (
    <Disclosure
      title={subgroup.title}
      open={open}
      onToggle={(next) => setOpen(subgroup.id, next)}
      className="au-resources__history-subgroup"
    >
      <div className="au-resources__history-grid">
        {subgroup.series.map((descriptor) => (
          <MetricHistoryChart
            key={seriesKeyId(descriptor.key)}
            title={seriesLabel(descriptor.key)}
            seriesKey={descriptor.key}
            unit={descriptor.unit}
            range={range}
          />
        ))}
      </div>
    </Disclosure>
  );
}
