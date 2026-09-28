import type { generated } from "../../../app/ipc/pillars";

type ResourceSnapshot = generated.resources.ResourceSnapshot;
type DiskStats = generated.resources.DiskStats;
type InterfaceStats = generated.resources.InterfaceStats;
type LinkSpeedSource = generated.resources.LinkSpeedSource;
type SeriesKey = generated.resources.SeriesKey;

/**
 * Mirrors `DEFAULT_LINK_SPEED_BPS` / `InterfaceStats::link_util_pct`
 * (`crates/uplink-proto/src/resources.rs`): an adapter with no reported speed, or a payload from
 * an agent that predates `effective_link_speed`, is measured against this 1 Gbps default.
 */
const DEFAULT_LINK_SPEED_BPS = 1_000_000_000;

const LINK_SPEED_SOURCE_LABELS: Record<LinkSpeedSource, string> = {
  Override: "override",
  Reported: "reported",
  Default: "default",
};

function formatMbps(bps: number): string {
  return `${(bps / 1_000_000).toLocaleString(undefined, { maximumFractionDigits: 3 })} Mbps`;
}

/** `null` when there's no data to derive a percentage from - callers must
 * render "unknown"/omit the gauge, never fabricate a 0. */
export function cpuPercent(snapshot: ResourceSnapshot | null): number | null {
  return snapshot?.cpu.total_pct ?? null;
}

export function memoryPercent(snapshot: ResourceSnapshot | null): number | null {
  if (!snapshot || snapshot.memory.total_bytes <= 0) return null;
  return (snapshot.memory.used_bytes / snapshot.memory.total_bytes) * 100;
}

/**
 * The disk the Disk ring tracks: the `uiStore.overviewDisk` mount-point preference (item 20-18)
 * when set, else the disk with `is_system` (item 20-1). `null` when nothing matches - no system
 * disk reported, or the preferred mount point is no longer present.
 */
export function selectedDisk(
  snapshot: ResourceSnapshot | null,
  overviewDisk: string | null,
): DiskStats | null {
  if (!snapshot) return null;
  if (overviewDisk !== null) {
    return snapshot.disks.find((disk) => disk.mount_point === overviewDisk) ?? null;
  }
  return snapshot.disks.find((disk) => disk.is_system) ?? null;
}

/**
 * I/O busy % of the selected disk (`selectedDisk`) - the share of the last tick the device spent
 * servicing I/O, NOT how full it is (that was this ring's pre-20-2 bug). `null` (unknown) when
 * there's no matching disk or it hasn't reported a busy % yet, never a fabricated 0.
 */
export function diskBusyPercent(
  snapshot: ResourceSnapshot | null,
  overviewDisk: string | null,
): number | null {
  return selectedDisk(snapshot, overviewDisk)?.busy_pct ?? null;
}

/**
 * The stored `DiskBusyPct` series key for the selected disk, keyed by `DiskStats.name` (item
 * 20-1's Outcome: on Windows this is the volume label, which can be empty or duplicated across
 * disks - the agent has no mount-point-keyed alternative). Only seeds from history when that name
 * is non-empty AND unique among the snapshot's disks; otherwise a shared/empty key would silently
 * seed the ring from the wrong disk's history, so this falls back to `null` (live-only, unknown
 * seed - see `useSeededSparkline`) instead.
 */
export function diskBusySeriesKey(
  snapshot: ResourceSnapshot | null,
  overviewDisk: string | null,
): SeriesKey | null {
  if (!snapshot) return null;
  const disk = selectedDisk(snapshot, overviewDisk);
  if (!disk || disk.name === "") return null;
  const matching = snapshot.disks.filter((candidate) => candidate.name === disk.name);
  if (matching.length !== 1) return null;
  return { metric: "DiskBusyPct", instance: disk.name };
}

/** The interface carrying the default route, or `null` when none is reported. */
export function primaryInterface(snapshot: ResourceSnapshot | null): InterfaceStats | null {
  return snapshot?.interfaces.find((iface) => iface.is_primary) ?? null;
}

/**
 * Mirrors `InterfaceStats::link_util_pct` (`crates/uplink-proto/src/resources.rs`, item 20-1):
 * `(rx_bps + tx_bps) * 8 / effective link speed * 100`, clamped 0-100. `null` until the primary
 * interface has reported both rates (first sample) or there is no primary interface - never a
 * fabricated 0.
 */
export function networkUtilPercent(snapshot: ResourceSnapshot | null): number | null {
  const primary = primaryInterface(snapshot);
  if (!primary || primary.rx_bps === null || primary.tx_bps === null) return null;
  const bytesPerSec = primary.rx_bps + primary.tx_bps;
  const speedBps = Math.max(1, primary.effective_link_speed?.bps ?? DEFAULT_LINK_SPEED_BPS);
  const pct = ((bytesPerSec * 8) / speedBps) * 100;
  return Number.isFinite(pct) ? Math.min(100, Math.max(0, pct)) : null;
}

/**
 * Detail line under the Network ring: the primary interface's name plus its effective link speed
 * and where that speed came from (reported, override, default 1 Gbps) - `null` when there's no
 * primary interface to describe.
 */
export function networkRingDetail(snapshot: ResourceSnapshot | null): string | null {
  const iface = primaryInterface(snapshot);
  if (!iface) return null;
  const effective = iface.effective_link_speed;
  const speed = effective
    ? `${formatMbps(effective.bps)} (${LINK_SPEED_SOURCE_LABELS[effective.source]})`
    : `${formatMbps(DEFAULT_LINK_SPEED_BPS)} (default)`;
  return `${iface.name} · ${speed}`;
}

/**
 * Busiest reported GPU - mirrors the agent's aggregate `gpu.util_pct` series (item 20-1: max
 * utilisation across non-software adapters), so the ring's live value matches what its sparkline
 * is seeded from. `null` when there is no GPU or none report utilisation.
 */
export function gpuPercent(snapshot: ResourceSnapshot | null): number | null {
  if (!snapshot || snapshot.gpus.length === 0) return null;
  const known = snapshot.gpus.map((gpu) => gpu.util_pct).filter((v): v is number => v !== null);
  if (known.length === 0) return null;
  return Math.max(...known);
}
