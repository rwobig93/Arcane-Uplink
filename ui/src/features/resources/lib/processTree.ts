import type { generated } from "../../../app/ipc/pillars";

type ProcessStats = generated.resources.ProcessStats;

export interface ProcessTreeNode {
  process: ProcessStats;
  depth: number;
  children: ProcessTreeNode[];
}

/**
 * Walks each process's `ppid` chain and returns the pid where a cycle would
 * first be re-entered (bad/racy sampler data, e.g. a PID recycled mid-walk).
 * That pid's parent link gets cut when building the tree so every process
 * still appears exactly once instead of being dropped or recursing forever.
 */
function findCycleEntries(processes: ProcessStats[]): Set<number> {
  const byPid = new Map(processes.map((p) => [p.pid, p]));
  const state = new Map<number, "visiting" | "done">();
  const entries = new Set<number>();

  function visit(pid: number): void {
    const status = state.get(pid);
    if (status === "done") return;
    if (status === "visiting") {
      entries.add(pid);
      return;
    }
    state.set(pid, "visiting");
    const parentPid = byPid.get(pid)?.ppid ?? null;
    if (parentPid !== null && parentPid !== pid && byPid.has(parentPid)) {
      visit(parentPid);
    }
    state.set(pid, "done");
  }

  for (const p of processes) visit(p.pid);
  return entries;
}

/**
 * Builds a process tree from flat `ProcessStats` via `ppid` (per
 * `temp/finished/2-13-phase3-backend-gaps.md`). Orphans - `ppid` is `null`
 * or points at a pid outside the current snapshot (the parent already
 * exited, or was excluded by a `Processes` request's `limit`) - become
 * roots, never dropped. Cycles are broken by `findCycleEntries` so bad data
 * can't cause infinite recursion.
 */
export function buildProcessTree(processes: ProcessStats[]): ProcessTreeNode[] {
  const byPid = new Map(processes.map((p) => [p.pid, p]));
  const cycleEntries = findCycleEntries(processes);
  const childrenByPid = new Map<number, ProcessStats[]>();
  const roots: ProcessStats[] = [];

  for (const p of processes) {
    const ppid = p.ppid;
    const isOrphan = ppid === null || ppid === p.pid || !byPid.has(ppid);
    if (isOrphan || cycleEntries.has(p.pid)) {
      roots.push(p);
      continue;
    }
    const siblings = childrenByPid.get(ppid);
    if (siblings) siblings.push(p);
    else childrenByPid.set(ppid, [p]);
  }

  function build(p: ProcessStats, depth: number): ProcessTreeNode {
    const children = childrenByPid.get(p.pid) ?? [];
    return { process: p, depth, children: children.map((c) => build(c, depth + 1)) };
  }

  return roots.map((p) => build(p, 0));
}

export interface FlatProcessRow {
  process: ProcessStats;
  depth: number;
}

/** Depth-first flattening of a process tree, parents immediately before their children. */
export function flattenProcessTree(nodes: ProcessTreeNode[]): FlatProcessRow[] {
  const rows: FlatProcessRow[] = [];
  const walk = (list: ProcessTreeNode[]): void => {
    for (const node of list) {
      rows.push({ process: node.process, depth: node.depth });
      walk(node.children);
    }
  };
  walk(nodes);
  return rows;
}
