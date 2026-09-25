import { useEffect, useRef, useState } from "react";
import type uPlot from "uplot";

import { Panel, RangePicker, TimeSeries } from "../../../design";
import { useTrafficHistory } from "../hooks/useTrafficHistory";
import { HISTORY_RANGE_IDS, HISTORY_RANGE_LABELS, type HistoryRangeId } from "../lib/timeRanges";

export interface AppHistoryChartProps {
  appIdentityId: string;
  appLabel: string;
}

/** Per-app up/down rate history chart (plan step 5). */
export function AppHistoryChart({ appIdentityId, appLabel }: AppHistoryChartProps) {
  const [range, setRange] = useState<HistoryRangeId>("1h");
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

  const { data, loading, degraded, error } = useTrafficHistory(appIdentityId, range, width);

  const chartData: uPlot.AlignedData = data
    ? [
        data.tx_bps.map((p) => p.ts_unix_ms / 1000),
        data.tx_bps.map((p) => p.value),
        data.rx_bps.map((p) => p.value),
      ]
    : [[], [], []];

  const empty = !data || loading || degraded !== null || error !== null;

  return (
    <Panel
      title={`Traffic history - ${appLabel}`}
      footer={
        <RangePicker
          ids={HISTORY_RANGE_IDS}
          labels={HISTORY_RANGE_LABELS}
          value={range}
          onChange={setRange}
          ariaLabel="History range"
        />
      }
    >
      <div ref={hostRef}>
        <TimeSeries
          data={chartData}
          series={[{ label: "Up" }, { label: "Down" }]}
          showLegend
          empty={empty}
          emptyMessage={
            degraded
              ? degraded.reason
              : error
                ? "History unavailable"
                : loading
                  ? "Loading..."
                  : "No data"
          }
        />
      </div>
    </Panel>
  );
}
