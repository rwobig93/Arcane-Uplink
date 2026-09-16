import { useState } from "react";

import { EmptyState } from "../../../design";
import { useSeriesList } from "../hooks/useSeriesList";
import { seriesKeyId, seriesLabel } from "../lib/seriesLabels";
import type { HistoryRangeId } from "../lib/timeRanges";
import { MetricHistoryChart } from "./MetricHistoryChart";
import { RangePicker } from "./RangePicker";

/**
 * Detail view (plan step 5): one shared range picker driving every
 * per-metric `TimeSeries` chart, one per series the store reports metadata
 * for (`ListSeries`). Per the plan's Corrections (2026-09-15), the fallback
 * marks `ListSeries` `degraded { reason }` - shown here instead of an empty
 * chart grid.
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

  return (
    <div className="au-resources__history">
      <RangePicker value={range} onChange={setRange} />
      {loading ? (
        <EmptyState title="Loading available metrics..." />
      ) : !series || series.length === 0 ? (
        <EmptyState title="No metrics reported yet" />
      ) : (
        <div className="au-resources__history-grid">
          {series.map((descriptor) => (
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
    </div>
  );
}
