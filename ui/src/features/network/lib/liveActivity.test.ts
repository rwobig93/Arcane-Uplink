import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { deriveNetworkDataAvailability } from "./degradedLabels";
import {
  appIdleSecs,
  flowIdleSecs,
  flowRowId,
  formatRateOrIdle,
  staleLabel,
  validateIdlePruneSecs,
} from "./liveActivity";

type FlowStat = generated.network.FlowStat;

function flow(overrides: Partial<FlowStat> = {}): FlowStat {
  return {
    app: {
      app_identity_id: "app-1",
      display_name: "curl",
      exe_path: null,
      pid: 10,
      services: [],
      systemd_unit: null,
    },
    transport: "Tcp",
    direction: "Outbound",
    remote: {
      ip: "93.184.216.34",
      port: 443,
      host: null,
      host_source: "None",
      geo: null,
      asn: null,
    },
    bytes_sent: 0,
    bytes_recv: 0,
    tx_bps: 0,
    rx_bps: 0,
    connection_count: 0,
    first_seen_unix_ms: 0,
    last_seen_unix_ms: 0,
    idle_secs: null,
    ...overrides,
  };
}

const withBytes = deriveNetworkDataAvailability({
  mode: "Full",
  byte_counts_available: true,
  all_processes_visible: true,
  dns_names_available: true,
  service_attribution_available: true,
  events_lost: 0,
  degraded_reason: null,
});
const connectionsOnly = deriveNetworkDataAvailability({
  mode: "ConnectionsOnly",
  byte_counts_available: false,
  all_processes_visible: true,
  dns_names_available: false,
  service_attribution_available: true,
  events_lost: 0,
  degraded_reason: "unprivileged",
});

describe("idle display", () => {
  it("shows 'idle Ns' instead of a zero rate for an idle flow", () => {
    expect(formatRateOrIdle(0, 7, withBytes)).toBe("idle 7s");
    // 2048 bytes/s * 8 = 16,384 bits/s = 16.4 Kbps - bits is the default network rate unit (20-5).
    expect(formatRateOrIdle(2048, null, withBytes)).toBe("16.4 Kbps");
  });

  it("never turns unknown into idle or zero without byte counts", () => {
    expect(formatRateOrIdle(null, 7, connectionsOnly)).toBe("unknown");
    expect(formatRateOrIdle(null, null, connectionsOnly)).toBe("unknown");
  });

  it("treats a missing idle_secs (older agent) as unknown", () => {
    const legacy = flow();
    delete (legacy as Partial<FlowStat>).idle_secs;
    expect(flowIdleSecs(legacy)).toBeNull();
  });

  it("calls an app idle only when all its flows are, for its shortest idle time", () => {
    expect(appIdleSecs([flow({ idle_secs: 9 }), flow({ idle_secs: 4 })])).toBe(4);
    expect(appIdleSecs([flow({ idle_secs: 9 }), flow({ idle_secs: null })])).toBeNull();
    expect(appIdleSecs([])).toBeNull();
  });
});

describe("flowRowId", () => {
  it("is stable across pushes and distinct per app, process and direction", () => {
    const base = flow();
    expect(flowRowId(flow())).toBe(flowRowId(base));
    const ids = new Set([
      flowRowId(base),
      flowRowId(flow({ app: { ...base.app, app_identity_id: "app-2" } })),
      flowRowId(flow({ app: { ...base.app, pid: 11 } })),
      flowRowId(flow({ direction: "Inbound" })),
      flowRowId(flow({ transport: "Udp" })),
    ]);
    expect(ids.size).toBe(5);
  });
});

describe("validateIdlePruneSecs", () => {
  it("accepts 5-300 whole seconds only", () => {
    expect(validateIdlePruneSecs(15).valid).toBe(true);
    expect(validateIdlePruneSecs(5).valid).toBe(true);
    expect(validateIdlePruneSecs(300).valid).toBe(true);
    expect(validateIdlePruneSecs(4).valid).toBe(false);
    expect(validateIdlePruneSecs(301).valid).toBe(false);
    expect(validateIdlePruneSecs(7.5).valid).toBe(false);
    expect(validateIdlePruneSecs(Number.NaN).valid).toBe(false);
  });
});

describe("staleLabel", () => {
  it("names the reason when there is one", () => {
    expect(staleLabel("agent gone")).toBe("Stale - live updates paused (agent gone)");
    expect(staleLabel(undefined)).toBe("Stale - live updates paused");
  });
});
