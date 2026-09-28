import type { generated } from "../../../app/ipc/pillars";
import type { ComboboxOption } from "../../../design";

type SeriesKey = generated.resources.SeriesKey;
type SeriesDescriptor = generated.resources.SeriesDescriptor;
type ResourceMetric = generated.resources.ResourceMetric;

/**
 * `ResourceMetric` -> the dotted segment `ResourceMetric::name` returns in
 * `crates/uplink-proto/src/resources.rs`. The wire only ever carries the
 * enum tag itself (e.g. `"CpuTotalPct"`, see the generated `ResourceMetric`
 * union), so there is no generated source for this string - it is
 * hand-mirrored from that `match` and must be kept in sync with it.
 */
const METRIC_NAME: Record<ResourceMetric, string> = {
  CpuTotalPct: "cpu.total_pct",
  CpuCorePct: "cpu.core_pct",
  CpuFrequencyMhz: "cpu.frequency_mhz",
  MemoryUsedBytes: "memory.used_bytes",
  SwapUsedBytes: "swap.used_bytes",
  DiskUsedBytes: "disk.used_bytes",
  DiskReadBps: "disk.read_bps",
  DiskWriteBps: "disk.write_bps",
  DiskBusyPct: "disk.busy_pct",
  NetRxBps: "net.rx_bps",
  NetTxBps: "net.tx_bps",
  NetworkUtilPct: "network.util_pct",
  GpuUtilPct: "gpu.util_pct",
  GpuMemoryUsedBytes: "gpu.memory_used_bytes",
  LoadAverage1m: "system.load_1m",
  PressureCpuSomeAvg10: "pressure.cpu_some_avg10",
  PressureMemorySomeAvg10: "pressure.memory_some_avg10",
  PressureIoSomeAvg10: "pressure.io_some_avg10",
  TemperatureCelsius: "sensor.temperature_c",
};

/** Human-readable label per metric, independent of the raw series name shown as the option's `description`. */
const METRIC_LABEL: Record<ResourceMetric, string> = {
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

const PILLAR_PREFIX = "resources";

/**
 * The exact store series name the alert engine matches against with `==`
 * (`crates/uplink-agent/src/alerts/engine.rs`) - mirrors
 * `SeriesKey::series_name` byte-for-byte: `resources.<metric>` or
 * `resources.<metric>[<instance>]`.
 */
export function seriesName(key: SeriesKey): string {
  const base = `${PILLAR_PREFIX}.${METRIC_NAME[key.metric]}`;
  return key.instance ? `${base}[${key.instance}]` : base;
}

function seriesOptionLabel(key: SeriesKey): string {
  const base = METRIC_LABEL[key.metric];
  return key.instance ? `${base} (${key.instance})` : base;
}

/** `SeriesDescriptor[]` (from `ListSeries`) -> `Combobox` options, sorted by display label. */
export function seriesDescriptorsToOptions(
  descriptors: readonly SeriesDescriptor[],
): ComboboxOption[] {
  return descriptors
    .map((descriptor) => ({
      value: seriesName(descriptor.key),
      label: seriesOptionLabel(descriptor.key),
      description: seriesName(descriptor.key),
    }))
    .sort((a, b) => a.label.localeCompare(b.label));
}
