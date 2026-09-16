import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { filterProcesses, sortProcesses } from "./processTable";

type ProcessStats = generated.resources.ProcessStats;

function process(overrides: Partial<ProcessStats> = {}): ProcessStats {
  return {
    pid: 1,
    start_time_ticks: 0,
    name: "proc",
    exe_path: null,
    app_identity_id: null,
    cpu_pct: 0,
    memory_bytes: 0,
    disk_read_bps: null,
    disk_write_bps: null,
    gpu_pct: null,
    ppid: null,
    ...overrides,
  };
}

describe("sortProcesses", () => {
  it("sorts descending by CPU", () => {
    const result = sortProcesses(
      [
        process({ pid: 1, cpu_pct: 5 }),
        process({ pid: 2, cpu_pct: 90 }),
        process({ pid: 3, cpu_pct: 40 }),
      ],
      "Cpu",
    );
    expect(result.map((p) => p.pid)).toEqual([2, 3, 1]);
  });

  it("sorts descending by memory", () => {
    const result = sortProcesses(
      [process({ pid: 1, memory_bytes: 100 }), process({ pid: 2, memory_bytes: 900 })],
      "Memory",
    );
    expect(result.map((p) => p.pid)).toEqual([2, 1]);
  });

  it("sorts by combined disk read+write, treating unknown IO as 0", () => {
    const result = sortProcesses(
      [
        process({ pid: 1, disk_read_bps: 10, disk_write_bps: 10 }),
        process({ pid: 2, disk_read_bps: null, disk_write_bps: null }),
        process({ pid: 3, disk_read_bps: 100, disk_write_bps: null }),
      ],
      "DiskIo",
    );
    expect(result.map((p) => p.pid)).toEqual([3, 1, 2]);
  });

  it("sorts by GPU, treating unknown GPU usage as 0", () => {
    const result = sortProcesses(
      [process({ pid: 1, gpu_pct: null }), process({ pid: 2, gpu_pct: 50 })],
      "Gpu",
    );
    expect(result.map((p) => p.pid)).toEqual([2, 1]);
  });

  it("does not mutate the input array", () => {
    const input = [process({ pid: 1, cpu_pct: 1 }), process({ pid: 2, cpu_pct: 2 })];
    sortProcesses(input, "Cpu");
    expect(input.map((p) => p.pid)).toEqual([1, 2]);
  });
});

describe("filterProcesses", () => {
  const processes = [
    process({ pid: 1, name: "chrome.exe", exe_path: "C:\\Program Files\\Chrome\\chrome.exe" }),
    process({ pid: 2, name: "svchost.exe", exe_path: null }),
  ];

  it("matches by name, case-insensitively", () => {
    expect(filterProcesses(processes, "CHROME").map((p) => p.pid)).toEqual([1]);
  });

  it("matches by executable path", () => {
    expect(filterProcesses(processes, "Program Files").map((p) => p.pid)).toEqual([1]);
  });

  it("returns everything for an empty/whitespace query", () => {
    expect(filterProcesses(processes, "   ")).toEqual(processes);
  });

  it("returns no rows when nothing matches", () => {
    expect(filterProcesses(processes, "no-such-process")).toEqual([]);
  });

  it("does not match a null exe_path", () => {
    expect(filterProcesses(processes, "svchost").map((p) => p.pid)).toEqual([2]);
  });
});
