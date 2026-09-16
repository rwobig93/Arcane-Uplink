import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { buildProcessTree, flattenProcessTree } from "./processTree";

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

describe("buildProcessTree", () => {
  it("nests children under their parent by pid/ppid", () => {
    const tree = buildProcessTree([
      process({ pid: 1, name: "init", ppid: null }),
      process({ pid: 2, name: "shell", ppid: 1 }),
      process({ pid: 3, name: "child", ppid: 2 }),
    ]);
    expect(tree).toHaveLength(1);
    expect(tree[0].process.name).toBe("init");
    expect(tree[0].children).toHaveLength(1);
    expect(tree[0].children[0].process.name).toBe("shell");
    expect(tree[0].children[0].depth).toBe(1);
    expect(tree[0].children[0].children[0].process.name).toBe("child");
    expect(tree[0].children[0].children[0].depth).toBe(2);
  });

  it("treats a null ppid as a root", () => {
    const tree = buildProcessTree([process({ pid: 1, ppid: null })]);
    expect(tree).toHaveLength(1);
    expect(tree[0].depth).toBe(0);
  });

  it("treats a ppid pointing outside the snapshot as an orphaned root, not dropped", () => {
    // pid 2's parent (pid 99) already exited / was excluded by the request's limit.
    const tree = buildProcessTree([process({ pid: 2, name: "orphan", ppid: 99 })]);
    expect(tree).toHaveLength(1);
    expect(tree[0].process.name).toBe("orphan");
  });

  it("treats a process reporting itself as its own parent as a root", () => {
    const tree = buildProcessTree([process({ pid: 5, ppid: 5 })]);
    expect(tree).toHaveLength(1);
    expect(tree[0].process.pid).toBe(5);
  });

  it("breaks a two-node cycle instead of dropping both nodes or recursing forever", () => {
    const tree = buildProcessTree([
      process({ pid: 1, name: "a", ppid: 2 }),
      process({ pid: 2, name: "b", ppid: 1 }),
    ]);
    const flat = flattenProcessTree(tree);
    // Both processes are visible exactly once - which one becomes the root
    // is an implementation detail (whichever is walked first), but no
    // process is lost and nothing recurses forever.
    expect(flat).toHaveLength(2);
    expect(flat.map((r) => r.process.pid).sort()).toEqual([1, 2]);
  });

  it("breaks a longer cycle (3 nodes) without infinite recursion", () => {
    const tree = buildProcessTree([
      process({ pid: 1, ppid: 3 }),
      process({ pid: 2, ppid: 1 }),
      process({ pid: 3, ppid: 2 }),
    ]);
    const flat = flattenProcessTree(tree);
    expect(flat).toHaveLength(3);
    expect(flat.map((r) => r.process.pid).sort()).toEqual([1, 2, 3]);
  });

  it("supports multiple independent roots", () => {
    const tree = buildProcessTree([
      process({ pid: 1, name: "root-a", ppid: null }),
      process({ pid: 2, name: "root-b", ppid: null }),
      process({ pid: 3, name: "child-of-a", ppid: 1 }),
    ]);
    expect(tree).toHaveLength(2);
  });
});

describe("flattenProcessTree", () => {
  it("orders rows depth-first with parents immediately before their children", () => {
    const tree = buildProcessTree([
      process({ pid: 1, name: "root", ppid: null }),
      process({ pid: 2, name: "child", ppid: 1 }),
      process({ pid: 3, name: "grandchild", ppid: 2 }),
    ]);
    const flat = flattenProcessTree(tree);
    expect(flat.map((r) => [r.process.name, r.depth])).toEqual([
      ["root", 0],
      ["child", 1],
      ["grandchild", 2],
    ]);
  });
});
