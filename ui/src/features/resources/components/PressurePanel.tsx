import { useState } from "react";

import { RangePicker, StatCard } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { HISTORY_RANGE_IDS, HISTORY_RANGE_LABELS, type HistoryRangeId } from "../lib/timeRanges";
import { MetricHistoryChart } from "./MetricHistoryChart";

type PressureStats = generated.resources.PressureStats;

export interface PressurePanelProps {
  /** `null` while loading/unknown; the panel is omitted entirely by the
   * caller on platforms without PSI (see `index.tsx`'s `pressure_available` check). */
  pressure: PressureStats | null;
}

/**
 * Linux-only PSI pressure panel (plan step 9): current `some avg10`
 * StatCards plus a `TimeSeries` history per metric, driven by its own range
 * picker (independent of the detail view's). Callers must feature-detect
 * via `ResourceCapabilities.pressure_available` and omit this component
 * entirely on Windows - it does not self-hide.
 */
export function PressurePanel({ pressure }: PressurePanelProps) {
  const [range, setRange] = useState<HistoryRangeId>("1h");

  return (
    <div className="au-resources__pressure">
      <div className="au-resources__pressure-stats">
        <StatCard
          label="CPU pressure"
          value={pressure ? pressure.cpu_some_avg10.toFixed(1) : undefined}
          unit="%"
          loading={pressure === null}
        />
        <StatCard
          label="Memory pressure"
          value={pressure ? pressure.memory_some_avg10.toFixed(1) : undefined}
          unit="%"
          loading={pressure === null}
        />
        <StatCard
          label="IO pressure"
          value={pressure ? pressure.io_some_avg10.toFixed(1) : undefined}
          unit="%"
          loading={pressure === null}
        />
      </div>
      <RangePicker
        ids={HISTORY_RANGE_IDS}
        labels={HISTORY_RANGE_LABELS}
        value={range}
        onChange={setRange}
        ariaLabel="Pressure history range"
      />
      <div className="au-resources__pressure-charts">
        <MetricHistoryChart
          title="CPU pressure"
          seriesKey={{ metric: "PressureCpuSomeAvg10", instance: null }}
          unit="%"
          range={range}
        />
        <MetricHistoryChart
          title="Memory pressure"
          seriesKey={{ metric: "PressureMemorySomeAvg10", instance: null }}
          unit="%"
          range={range}
        />
        <MetricHistoryChart
          title="IO pressure"
          seriesKey={{ metric: "PressureIoSomeAvg10", instance: null }}
          unit="%"
          range={range}
        />
      </div>
    </div>
  );
}
