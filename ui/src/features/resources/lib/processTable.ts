import type { generated } from "../../../app/ipc/pillars";

type ProcessStats = generated.resources.ProcessStats;
type ProcessSort = generated.resources.ProcessSort;

/** Mirrors the wire `ProcessSort` used to request the agent's top-N (see `api/resourcesClient.ts`),
 * reused here for the table's own client-side re-sort so both stay in lock-step. */
const SORT_ACCESSORS: Record<ProcessSort, (p: ProcessStats) => number> = {
  Cpu: (p) => p.cpu_pct,
  Memory: (p) => p.memory_bytes,
  DiskIo: (p) => (p.disk_read_bps ?? 0) + (p.disk_write_bps ?? 0),
  Gpu: (p) => p.gpu_pct ?? 0,
};

/** Descending sort by one of the process table's numeric columns. */
export function sortProcesses(processes: ProcessStats[], sort: ProcessSort): ProcessStats[] {
  const accessor = SORT_ACCESSORS[sort];
  return [...processes].sort((a, b) => accessor(b) - accessor(a));
}

/**
 * Case-insensitive substring match against process name or executable path.
 * An empty/whitespace-only query matches everything (no filter applied).
 */
export function filterProcesses(processes: ProcessStats[], query: string): ProcessStats[] {
  const needle = query.trim().toLowerCase();
  if (!needle) return processes;
  return processes.filter(
    (p) =>
      p.name.toLowerCase().includes(needle) ||
      (p.exe_path?.toLowerCase().includes(needle) ?? false),
  );
}
