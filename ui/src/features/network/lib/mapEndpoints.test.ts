import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { endpointRegion, mapEndpointsFromFlows } from "./mapEndpoints";

type FlowStat = generated.network.FlowStat;
type RemoteEndpoint = generated.network.RemoteEndpoint;

function remote(overrides: Partial<RemoteEndpoint> = {}): RemoteEndpoint {
  return {
    ip: "93.184.216.34",
    port: 443,
    host: null,
    host_source: "None",
    geo: null,
    asn: null,
    ...overrides,
  };
}

function flow(endpoint: RemoteEndpoint): FlowStat {
  return {
    app: {
      app_identity_id: "app-1",
      display_name: "curl",
      exe_path: null,
      pid: null,
      services: [],
      systemd_unit: null,
    },
    transport: "Tcp",
    direction: "Outbound",
    remote: endpoint,
    bytes_sent: null,
    bytes_recv: null,
    tx_bps: null,
    rx_bps: null,
    connection_count: 1,
    first_seen_unix_ms: 0,
    last_seen_unix_ms: 1,
    idle_secs: null,
  };
}

describe("mapEndpointsFromFlows", () => {
  it("plots an endpoint whose enrichment supplied both coordinates", () => {
    const points = mapEndpointsFromFlows([
      flow(
        remote({
          geo: { lat: 59.3247, lon: 18.056, country_code: "SE", city: "Stockholm" },
          asn: { number: 29518, org: "Bredband2" },
        }),
      ),
    ]);
    expect(points).toEqual([
      {
        id: "93.184.216.34:443",
        lat: 59.3247,
        lon: 18.056,
        regionKey: "asn:29518",
        regionLabel: "AS29518 - Bredband2 (SE)",
      },
    ]);
  });

  it("omits endpoints with no geo at all - private/bogon addresses and degraded mode", () => {
    expect(mapEndpointsFromFlows([flow(remote({ ip: "10.0.0.1" }))])).toEqual([]);
  });

  it("omits an endpoint missing a coordinate instead of plotting it at 0", () => {
    const points = mapEndpointsFromFlows([
      flow(remote({ geo: { lat: 51.5, lon: null, country_code: "GB", city: null } })),
      flow(
        remote({ ip: "1.1.1.1", geo: { lat: null, lon: 18.0, country_code: null, city: null } }),
      ),
    ]);
    expect(points).toEqual([]);
  });

  it("plots one point per distinct ip:port", () => {
    const geo = { lat: 1, lon: 2, country_code: "US", city: null };
    const points = mapEndpointsFromFlows([
      flow(remote({ geo })),
      flow(remote({ geo })),
      flow(remote({ geo, port: 80 })),
    ]);
    expect(points.map((p) => p.id)).toEqual(["93.184.216.34:443", "93.184.216.34:80"]);
  });
});

describe("endpointRegion", () => {
  it("prefers ASN, falls back to country, then to an explicit unknown bucket", () => {
    expect(endpointRegion(remote({ asn: { number: 15169, org: null } })).key).toBe("asn:15169");
    expect(
      endpointRegion(remote({ geo: { lat: null, lon: null, country_code: "DE", city: null } })),
    ).toEqual({ key: "country:DE", label: "DE" });
    expect(endpointRegion(remote())).toEqual({ key: "unknown", label: "Unknown region" });
  });
});
