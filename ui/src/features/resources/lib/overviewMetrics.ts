import type { generated } from "../../../app/ipc/pillars";

type ResourceSnapshot = generated.resources.ResourceSnapshot;

/**
 * No collector reports a network link's capacity, so the overview HUD's
 * network `Gauge` (plan step 4 asks for a ring per CPU/mem/disk/net/GPU)
 * expresses combined throughput as a percentage of this assumed ceiling
 * (1000 Mbps) rather than an unrelated 0-100 scale with no denominator.
 * Documented here as a known rough scale, not a real link-speed reading.
 */
export const NETWORK_GAUGE_MAX_BYTES_PER_SEC = 125_000_000;

/** `null` when there's no data to derive a percentage from - callers must
 * render "unknown"/omit the gauge, never fabricate a 0. */
export function cpuPercent(snapshot: ResourceSnapshot | null): number | null {
  return snapshot?.cpu.total_pct ?? null;
}

export function memoryPercent(snapshot: ResourceSnapshot | null): number | null {
  if (!snapshot || snapshot.memory.total_bytes <= 0) return null;
  return (snapshot.memory.used_bytes / snapshot.memory.total_bytes) * 100;
}

/** Aggregate used% across every reported disk, `null` when none are reported. */
export function diskPercent(snapshot: ResourceSnapshot | null): number | null {
  if (!snapshot || snapshot.disks.length === 0) return null;
  const totalBytes = snapshot.disks.reduce((sum, d) => sum + d.total_bytes, 0);
  if (totalBytes <= 0) return null;
  const usedBytes = snapshot.disks.reduce((sum, d) => sum + d.used_bytes, 0);
  return (usedBytes / totalBytes) * 100;
}

/** Combined rx+tx throughput across every interface, as a % of `NETWORK_GAUGE_MAX_BYTES_PER_SEC`. */
export function networkPercent(snapshot: ResourceSnapshot | null): number | null {
  if (!snapshot || snapshot.interfaces.length === 0) return null;
  let totalBps = 0;
  let anyKnown = false;
  for (const iface of snapshot.interfaces) {
    if (iface.rx_bps !== null) {
      totalBps += iface.rx_bps;
      anyKnown = true;
    }
    if (iface.tx_bps !== null) {
      totalBps += iface.tx_bps;
      anyKnown = true;
    }
  }
  if (!anyKnown) return null;
  return Math.min(100, (totalBps / NETWORK_GAUGE_MAX_BYTES_PER_SEC) * 100);
}

/** Average GPU utilization across every reported GPU, `null` when there is no GPU or none report utilization. */
export function gpuPercent(snapshot: ResourceSnapshot | null): number | null {
  if (!snapshot || snapshot.gpus.length === 0) return null;
  const known = snapshot.gpus.map((g) => g.util_pct).filter((v): v is number => v !== null);
  if (known.length === 0) return null;
  return known.reduce((sum, v) => sum + v, 0) / known.length;
}
