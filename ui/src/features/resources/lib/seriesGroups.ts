import type { generated } from "../../../app/ipc/pillars";

type ResourceMetric = generated.resources.ResourceMetric;
type SeriesDescriptor = generated.resources.SeriesDescriptor;

export type SeriesGroupId = "cpu" | "memory" | "disk" | "network" | "gpu" | "pressure" | "sensors";

/** Per-core CPU series, nested under the CPU group and collapsed by default
 * (plan step 2/3) - the only sub-group today, but structured so a future
 * group could add its own. */
export interface SeriesSubgroup {
  id: string;
  title: string;
  series: SeriesDescriptor[];
  defaultOpen: boolean;
}

export interface SeriesGroup {
  id: SeriesGroupId;
  title: string;
  /** Series shown directly under the group (excludes anything pulled into `subgroup`). */
  series: SeriesDescriptor[];
  subgroup: SeriesSubgroup | null;
}

/** `resources` pillar `ResourceMetric` -> display group, mirroring the
 * `metric.name()` prefixes in `crates/uplink-proto/src/resources.rs`
 * (`cpu.`, `memory.`, `disk.`, `net.`, `gpu.`, `pressure.`, `sensor.`).
 * `swap.used_bytes` groups with Memory and `system.load_1m` groups with CPU
 * since neither prefix has its own section in the plan's ordering. */
const METRIC_GROUP: Record<ResourceMetric, SeriesGroupId> = {
  CpuTotalPct: "cpu",
  CpuCorePct: "cpu",
  CpuFrequencyMhz: "cpu",
  LoadAverage1m: "cpu",
  MemoryUsedBytes: "memory",
  SwapUsedBytes: "memory",
  DiskUsedBytes: "disk",
  DiskReadBps: "disk",
  DiskWriteBps: "disk",
  DiskBusyPct: "disk",
  NetRxBps: "network",
  NetTxBps: "network",
  GpuUtilPct: "gpu",
  GpuMemoryUsedBytes: "gpu",
  PressureCpuSomeAvg10: "pressure",
  PressureMemorySomeAvg10: "pressure",
  PressureIoSomeAvg10: "pressure",
  TemperatureCelsius: "sensors",
};

const GROUP_TITLES: Record<SeriesGroupId, string> = {
  cpu: "CPU",
  memory: "Memory",
  disk: "Disk",
  network: "Network",
  gpu: "GPU",
  pressure: "Pressure",
  sensors: "Sensors",
};

/** Display order (plan step 2): CPU, Memory, Disk, Network, GPU, Pressure, Sensors. */
const GROUP_ORDER: SeriesGroupId[] = [
  "cpu",
  "memory",
  "disk",
  "network",
  "gpu",
  "pressure",
  "sensors",
];

export const CPU_CORES_SUBGROUP_ID = "cpu.cores";

/**
 * Groups series descriptors by metric prefix, in the plan's fixed display
 * order, omitting empty groups. Within CPU, per-core series (`CpuCorePct`,
 * one per core) are pulled into a `subgroup` that starts collapsed - every
 * other group and the CPU group's direct series start expanded.
 */
export function groupSeries(series: SeriesDescriptor[]): SeriesGroup[] {
  const byGroup = new Map<SeriesGroupId, SeriesDescriptor[]>();
  for (const descriptor of series) {
    const groupId = METRIC_GROUP[descriptor.key.metric];
    const bucket = byGroup.get(groupId);
    if (bucket) bucket.push(descriptor);
    else byGroup.set(groupId, [descriptor]);
  }

  const groups: SeriesGroup[] = [];
  for (const id of GROUP_ORDER) {
    const bucket = byGroup.get(id);
    if (!bucket || bucket.length === 0) continue;

    if (id === "cpu") {
      const cores = bucket.filter((descriptor) => descriptor.key.metric === "CpuCorePct");
      const rest = bucket.filter((descriptor) => descriptor.key.metric !== "CpuCorePct");
      groups.push({
        id,
        title: GROUP_TITLES[id],
        series: rest,
        subgroup:
          cores.length > 0
            ? { id: CPU_CORES_SUBGROUP_ID, title: "Cores", series: cores, defaultOpen: false }
            : null,
      });
    } else {
      groups.push({ id, title: GROUP_TITLES[id], series: bucket, subgroup: null });
    }
  }
  return groups;
}
