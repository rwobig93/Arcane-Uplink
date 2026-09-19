import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { aggregateFlowsByHost } from "./aggregateByHost";

type FlowStat = generated.network.FlowStat;

function flow(overrides: Partial<FlowStat> = {}): FlowStat {
  return {
    app: {
      app_identity_id: "app-1",
      display_name: "App One",
      exe_path: null,
      pid: 1,
      services: [],
      systemd_unit: null,
    },
    transport: "Tcp",
    direction: "Outbound",
    remote: {
      ip: "1.2.3.4",
      port: 443,
      host: "example.com",
      host_source: "DnsObserved",
      geo: null,
      asn: null,
    },
    bytes_sent: 100,
    bytes_recv: 200,
    tx_bps: 1,
    rx_bps: 2,
    connection_count: 1,
    first_seen_unix_ms: 0,
    last_seen_unix_ms: 0,
    idle_secs: null,
    ...overrides,
  };
}

describe("aggregateFlowsByHost", () => {
  it("groups flows by remote IP across apps", () => {
    const result = aggregateFlowsByHost([
      flow({ app: { ...flow().app, app_identity_id: "app-1" }, bytes_sent: 100, bytes_recv: 200 }),
      flow({ app: { ...flow().app, app_identity_id: "app-2" }, bytes_sent: 50, bytes_recv: 25 }),
    ]);
    expect(result).toHaveLength(1);
    expect(result[0].bytesSent).toBe(150);
    expect(result[0].bytesRecv).toBe(225);
    expect(result[0].connectionCount).toBe(2);
    expect(result[0].appIdentityIds.sort()).toEqual(["app-1", "app-2"]);
  });

  it("keeps separate hosts as separate rows", () => {
    const result = aggregateFlowsByHost([
      flow({
        remote: { ip: "1.1.1.1", port: 443, host: null, host_source: "None", geo: null, asn: null },
      }),
      flow({
        remote: { ip: "2.2.2.2", port: 443, host: null, host_source: "None", geo: null, asn: null },
      }),
    ]);
    expect(result.map((r) => r.key).sort()).toEqual(["1.1.1.1", "2.2.2.2"]);
  });

  it("never sums a null byte count into a real one - the aggregate goes unknown instead", () => {
    const result = aggregateFlowsByHost([
      flow({ bytes_sent: 100, bytes_recv: 200 }),
      flow({ bytes_sent: null, bytes_recv: null }),
    ]);
    expect(result[0].bytesSent).toBeNull();
    expect(result[0].bytesRecv).toBeNull();
  });

  it("badges encrypted DNS on the aggregate host label", () => {
    const result = aggregateFlowsByHost([
      flow({
        remote: { ip: "9.9.9.9", port: 443, host: null, host_source: "None", geo: null, asn: null },
      }),
    ]);
    expect(result[0].encryptedDns).toBe(true);
  });
});
