import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import {
  hopLatencyHistoryFromRuns,
  hopLossHistoryFromRuns,
  lossHistoryFromRuns,
} from "./runsHistory";

type ProbeRun = generated.reachability.ProbeRun;

function run(overrides: Partial<ProbeRun> = {}): ProbeRun {
  return {
    target_id: "t1",
    started_unix_ms: 0,
    finished_unix_ms: 1,
    resolved_address: "10.0.0.1",
    protocol: "Icmp",
    mode: "Privileged",
    ping: {
      sent: 10,
      received: 10,
      loss_pct: 0,
      rtt_min_ms: 1,
      rtt_avg_ms: 2,
      rtt_max_ms: 3,
      jitter_ms: 0.1,
    },
    hops: [],
    destination_reached: true,
    failure: null,
    ...overrides,
  };
}

describe("lossHistoryFromRuns", () => {
  it("orders points oldest first from each run's loss_pct", () => {
    const points = lossHistoryFromRuns([
      run({ started_unix_ms: 2000, ping: { ...run().ping, loss_pct: 50 } }),
      run({ started_unix_ms: 1000, ping: { ...run().ping, loss_pct: 10 } }),
    ]);
    expect(points).toEqual([
      { ts_unix_ms: 1000, value: 10 },
      { ts_unix_ms: 2000, value: 50 },
    ]);
  });
});

describe("hopLatencyHistoryFromRuns", () => {
  it("skips runs where the hop didn't reply, never fabricating a 0", () => {
    const points = hopLatencyHistoryFromRuns(
      [
        run({
          started_unix_ms: 1000,
          hops: [
            {
              ttl: 3,
              address: "10.0.0.3",
              sent: 10,
              received: 0,
              loss_pct: 100,
              rtt_min_ms: null,
              rtt_avg_ms: null,
              rtt_max_ms: null,
              jitter_ms: null,
              last_rtt_ms: null,
              enrichment: null,
            },
          ],
        }),
        run({
          started_unix_ms: 2000,
          hops: [
            {
              ttl: 3,
              address: "10.0.0.3",
              sent: 10,
              received: 10,
              loss_pct: 0,
              rtt_min_ms: 4,
              rtt_avg_ms: 5,
              rtt_max_ms: 6,
              jitter_ms: 0.2,
              last_rtt_ms: 6,
              enrichment: null,
            },
          ],
        }),
      ],
      3,
      "10.0.0.3",
    );
    expect(points).toEqual([{ ts_unix_ms: 2000, value: 5 }]);
  });

  it("returns no points when the hop never appears in range", () => {
    expect(hopLatencyHistoryFromRuns([run()], 3, "10.0.0.3")).toEqual([]);
  });
});

describe("hopLossHistoryFromRuns", () => {
  it("includes a hop's loss_pct even when it fully dropped (0 is a real measured value, not a gap)", () => {
    const points = hopLossHistoryFromRuns(
      [
        run({
          started_unix_ms: 1000,
          hops: [
            {
              ttl: 3,
              address: "10.0.0.3",
              sent: 10,
              received: 0,
              loss_pct: 100,
              rtt_min_ms: null,
              rtt_avg_ms: null,
              rtt_max_ms: null,
              jitter_ms: null,
              last_rtt_ms: null,
              enrichment: null,
            },
          ],
        }),
      ],
      3,
      "10.0.0.3",
    );
    expect(points).toEqual([{ ts_unix_ms: 1000, value: 100 }]);
  });
});
