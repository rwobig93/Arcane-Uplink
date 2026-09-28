import type uPlot from "uplot";

import { Panel, TimeSeries } from "../../../design";
import { useChartPointCount } from "../hooks/useChartPointCount";
import { useSeriesHistory } from "../hooks/useSeriesHistory";
import type { generated } from "../../../app/ipc/pillars";
import { formatResourceHistoryValue, metricPanelTitle, scaleMetricUnit } from "../lib/metricUnits";
import type { HistoryRangeId } from "../lib/timeRanges";

type SeriesKey = generated.resources.SeriesKey;

export interface MetricHistoryChartProps {
  title: string;
  seriesKey: SeriesKey;
  unit?: string;
  range: HistoryRangeId;
}

/**
 * One metric's `TimeSeries` history (plan step 5), sized to its own
 * rendered pixel width via `useChartPointCount` - `range` is shared/driven
 * by the parent's single range picker per the plan ("a time range picker...
 * driving which rollup tier is queried"). Degraded/loading/error states
 * render as the chart's empty message instead of a blank or fabricated
 * chart, per the plan's Corrections (2026-09-15): "range picker and history
 * charts show the reason, not empty charts."
 */
export function MetricHistoryChart({ title, seriesKey, unit, range }: MetricHistoryChartProps) {
  const { containerRef, pointCount } = useChartPointCount(range);
  const { data, loading, degraded, error } = useSeriesHistory(
    seriesKey.metric,
    seriesKey.instance,
    range,
    pointCount,
  );

  // Scaled feature-locally (17-4) so `TimeSeries` - shared with network, reachability and installs
  // - never has to learn about bytes; `scaleMetricUnit` is a no-op for every non-byte unit, and the
  // call with `[]` before data arrives still resolves the right display unit for the title below.
  const { values: scaledValues, unit: displayUnit } = scaleMetricUnit(
    unit,
    data ? data.points.map((p) => p.value) : [],
    seriesKey.metric,
  );
  const chartData: uPlot.AlignedData = data
    ? [data.points.map((p) => p.ts_unix_ms / 1000), scaledValues]
    : [[], []];

  const empty = !data || loading || degraded !== null || error !== null;
  const emptyMessage = degraded
    ? degraded.reason
    : error
      ? "History unavailable"
      : loading
        ? "Loading..."
        : "No data";

  return (
    <Panel title={metricPanelTitle(title, displayUnit)}>
      <div ref={containerRef}>
        <TimeSeries
          data={chartData}
          series={[{ label: title }]}
          height={120}
          showLegend
          empty={empty}
          emptyMessage={emptyMessage}
          formatValue={formatResourceHistoryValue}
        />
      </div>
    </Panel>
  );
}
