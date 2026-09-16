import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { computePathLayout, hopSeverity, ORIGIN_NODE_ID } from "./pathLayout";

type HopStat = generated.reachability.HopStat;

function hop(overrides: Partial<HopStat> = {}): HopStat {
  return {
    ttl: 1,
    address: "10.0.0.1",
    sent: 10,
    received: 10,
    loss_pct: 0,
    rtt_min_ms: 1,
    rtt_avg_ms: 2,
    rtt_max_ms: 3,
    jitter_ms: 0.5,
    last_rtt_ms: 4,
    enrichment: null,
    ...overrides,
  };
}

/** A 30-hop fixture with ECMP branches (two parallel next-hops) at ttl 5 and 6. */
function ecmpFixture(): HopStat[] {
  const hops: HopStat[] = [];
  for (let ttl = 1; ttl <= 30; ttl += 1) {
    if (ttl === 5 || ttl === 6) {
      hops.push(hop({ ttl, address: `10.0.${ttl}.1` }));
      hops.push(hop({ ttl, address: `10.0.${ttl}.2` }));
    } else {
      hops.push(hop({ ttl, address: `10.0.${ttl}.1` }));
    }
  }
  return hops;
}

describe("hopSeverity", () => {
  it("is unknown for a hop with no reply, never a fabricated ok/danger", () => {
    expect(hopSeverity(hop({ address: null, loss_pct: 0 }))).toBe("unknown");
  });

  it("is ok for a fully-responding hop", () => {
    expect(hopSeverity(hop({ loss_pct: 0 }))).toBe("ok");
  });

  it("is warning for partial loss", () => {
    expect(hopSeverity(hop({ loss_pct: 20 }))).toBe("warning");
  });

  it("is danger for majority loss", () => {
    expect(hopSeverity(hop({ loss_pct: 80 }))).toBe("danger");
  });
});

describe("computePathLayout", () => {
  it("lays out 30 hops with ECMP branches without overlapping positions or undefined edges", () => {
    const { nodes, edges } = computePathLayout(ecmpFixture());

    // origin + 28 single-hop ttls + 2 ECMP ttls * 2 branches = 1 + 28 + 4 = 33
    expect(nodes).toHaveLength(33);

    const positions = new Set(nodes.map((n) => `${n.x}:${n.y}`));
    expect(positions.size).toBe(nodes.length);

    const nodeIds = new Set(nodes.map((n) => n.id));
    for (const edge of edges) {
      expect(nodeIds.has(edge.source)).toBe(true);
      expect(nodeIds.has(edge.target)).toBe(true);
    }
  });

  it("renders ECMP branches as parallel nodes at the same distance, not a forced linear chain", () => {
    const { nodes } = computePathLayout(ecmpFixture());
    const ttl5Nodes = nodes.filter((n) => n.ttl === 5);
    expect(ttl5Nodes).toHaveLength(2);
    expect(new Set(ttl5Nodes.map((n) => n.x)).size).toBe(1); // same distance (x)
    expect(new Set(ttl5Nodes.map((n) => n.y)).size).toBe(2); // distinct branches (y)
  });

  it("connects every node in a ttl group to every node in the adjacent group (ECMP fan-out)", () => {
    const { edges } = computePathLayout([
      hop({ ttl: 1, address: "a" }),
      hop({ ttl: 2, address: "b1" }),
      hop({ ttl: 2, address: "b2" }),
    ]);
    const ttl1To2 = edges.filter((e) => e.source === "1:0");
    expect(ttl1To2).toHaveLength(2);
    expect(edges.some((e) => e.source === ORIGIN_NODE_ID && e.target === "1:0")).toBe(true);
  });

  it("highlights the blamed hop by ttl and address", () => {
    const { nodes } = computePathLayout(
      [hop({ ttl: 3, address: "10.0.3.1" }), hop({ ttl: 4, address: "10.0.4.1" })],
      { blamedHop: { ttl: 4, address: "10.0.4.1", enrichment: null } },
    );
    expect(nodes.find((n) => n.ttl === 4)?.blamed).toBe(true);
    expect(nodes.find((n) => n.ttl === 3)?.blamed).toBe(false);
  });

  it("marks a changed hop from the engine's PathChanged baseline/observed arrays", () => {
    const { nodes } = computePathLayout([hop({ ttl: 1, address: "new-hop" })], {
      pathChange: {
        target_id: "t1",
        baseline: ["old-hop"],
        observed: ["new-hop"],
        ts_unix_ms: 0,
      },
    });
    expect(nodes.find((n) => n.ttl === 1)?.diff).toBe("changed");
  });

  it("marks an added hop when the baseline had none at that ttl", () => {
    const { nodes } = computePathLayout([hop({ ttl: 1, address: "new-hop" })], {
      pathChange: { target_id: "t1", baseline: [null], observed: ["new-hop"], ts_unix_ms: 0 },
    });
    expect(nodes.find((n) => n.ttl === 1)?.diff).toBe("added");
  });

  it("marks unchanged when baseline and observed agree", () => {
    const { nodes } = computePathLayout([hop({ ttl: 1, address: "same-hop" })], {
      pathChange: {
        target_id: "t1",
        baseline: ["same-hop"],
        observed: ["same-hop"],
        ts_unix_ms: 0,
      },
    });
    expect(nodes.find((n) => n.ttl === 1)?.diff).toBe("unchanged");
  });
});
