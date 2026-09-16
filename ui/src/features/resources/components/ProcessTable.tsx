import { useMemo, useState } from "react";

import { createDataTableColumnHelper, DataTable } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { buildProcessTree, flattenProcessTree } from "../lib/processTree";
import { filterProcesses, sortProcesses } from "../lib/processTable";

type ProcessStats = generated.resources.ProcessStats;
type ProcessSort = generated.resources.ProcessSort;

export interface ProcessTableProps {
  processes: ProcessStats[];
}

interface ProcessRow {
  process: ProcessStats;
  depth: number;
}

const SORT_OPTIONS: { value: ProcessSort; label: string }[] = [
  { value: "Cpu", label: "CPU" },
  { value: "Memory", label: "Memory" },
  { value: "DiskIo", label: "Disk IO" },
  { value: "Gpu", label: "GPU" },
];

function formatRate(value: number | null): string {
  if (value === null) return "unknown";
  if (value < 1024) return `${value.toFixed(0)} B/s`;
  return `${(value / 1024).toFixed(1)} KB/s`;
}

function formatBytes(value: number): string {
  if (value < 1024 * 1024) return `${(value / 1024).toFixed(1)} KB`;
  return `${(value / 1024 / 1024).toFixed(1)} MB`;
}

const columnHelper = createDataTableColumnHelper<ProcessRow>();

/**
 * Read-only process table (plan step 7): virtualised via the shared
 * `DataTable`, with a search/filter box, a client-side sort control, and a
 * tree/flat toggle built from `ppid` (item 2-13). No kill/priority or other
 * mutating row action is rendered anywhere here, per the plan's
 * out-of-scope note.
 */
export function ProcessTable({ processes }: ProcessTableProps) {
  const [search, setSearch] = useState("");
  const [sort, setSort] = useState<ProcessSort>("Cpu");
  const [treeView, setTreeView] = useState(false);

  const rows = useMemo<ProcessRow[]>(() => {
    if (treeView && !search.trim()) {
      return flattenProcessTree(buildProcessTree(processes));
    }
    const filtered = filterProcesses(processes, search);
    return sortProcesses(filtered, sort).map((process) => ({ process, depth: 0 }));
  }, [processes, search, sort, treeView]);

  const columns = [
    columnHelper.accessor((row) => row.process.name, {
      id: "name",
      header: "Name",
      cell: (info) => (
        <span style={{ paddingLeft: info.row.original.depth * 16 }}>{info.getValue()}</span>
      ),
    }),
    columnHelper.accessor((row) => row.process.pid, { id: "pid", header: "PID" }),
    columnHelper.accessor((row) => row.process.cpu_pct, {
      id: "cpu",
      header: "CPU",
      cell: (info) => `${info.getValue().toFixed(1)}%`,
    }),
    columnHelper.accessor((row) => row.process.memory_bytes, {
      id: "memory",
      header: "Memory",
      cell: (info) => formatBytes(info.getValue()),
    }),
    columnHelper.accessor((row) => row.process.disk_read_bps, {
      id: "diskRead",
      header: "Disk read",
      cell: (info) => formatRate(info.getValue()),
    }),
    columnHelper.accessor((row) => row.process.disk_write_bps, {
      id: "diskWrite",
      header: "Disk write",
      cell: (info) => formatRate(info.getValue()),
    }),
    columnHelper.accessor((row) => row.process.gpu_pct, {
      id: "gpu",
      header: "GPU",
      cell: (info) => (info.getValue() === null ? "unknown" : `${info.getValue()?.toFixed(1)}%`),
    }),
  ];

  return (
    <div className="au-resources__process-table">
      <div className="au-resources__process-controls">
        <label htmlFor="process-search">Search</label>
        <input
          id="process-search"
          type="search"
          value={search}
          onChange={(e) => setSearch(e.target.value)}
          placeholder="Filter by name or path"
        />
        <label htmlFor="process-sort">Sort by</label>
        <select
          id="process-sort"
          value={sort}
          onChange={(e) => setSort(e.target.value as ProcessSort)}
          disabled={treeView && !search.trim()}
        >
          {SORT_OPTIONS.map((opt) => (
            <option key={opt.value} value={opt.value}>
              {opt.label}
            </option>
          ))}
        </select>
        <button type="button" aria-pressed={treeView} onClick={() => setTreeView((v) => !v)}>
          {treeView ? "Tree view" : "Flat view"}
        </button>
      </div>
      <DataTable
        data={rows}
        columns={columns}
        getRowId={(row) => String(row.process.pid)}
        height={480}
        emptyMessage="No processes match"
      />
    </div>
  );
}
