import type { generated } from "../../../app/ipc/pillars";

type SeriesKey = generated.resources.SeriesKey;
type ResourceMetric = generated.resources.ResourceMetric;

const METRIC_LABELS: Record<ResourceMetric, string> = {
  CpuTotalPct: "CPU total",
  CpuCorePct: "CPU core",
  CpuFrequencyMhz: "CPU frequency",
  MemoryUsedBytes: "Memory used",
  SwapUsedBytes: "Swap used",
  DiskUsedBytes: "Disk used",
  DiskReadBps: "Disk read",
  DiskWriteBps: "Disk write",
  DiskBusyPct: "Disk busy",
  NetRxBps: "Network in",
  NetTxBps: "Network out",
  NetworkUtilPct: "Network link utilization",
  GpuUtilPct: "GPU utilization",
  GpuMemoryUsedBytes: "GPU memory used",
  LoadAverage1m: "Load average (1m)",
  PressureCpuSomeAvg10: "CPU pressure (some, 10s avg)",
  PressureMemorySomeAvg10: "Memory pressure (some, 10s avg)",
  PressureIoSomeAvg10: "IO pressure (some, 10s avg)",
  TemperatureCelsius: "Temperature",
};

/** Human-readable label for a `SeriesKey`, e.g. "Disk read (nvme0n1)". */
export function seriesLabel(key: SeriesKey): string {
  const base = METRIC_LABELS[key.metric];
  return key.instance ? `${base} (${key.instance})` : base;
}

/** Stable string key for using a `SeriesKey` as a React list key / map key. */
export function seriesKeyId(key: SeriesKey): string {
  return `${key.metric}:${key.instance ?? ""}`;
}
