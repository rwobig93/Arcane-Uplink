import { render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { mockOffsetDimensions, restoreOffsetDimensions } from "../../../test/mockOffsetDimensions";
import { deriveNetworkDataAvailability } from "../lib/degradedLabels";
import { EndpointsTable } from "./EndpointsTable";

type FlowStat = generated.network.FlowStat;
type RemoteEndpoint = generated.network.RemoteEndpoint;

const availability = deriveNetworkDataAvailability({
  mode: "Full",
  byte_counts_available: true,
  all_processes_visible: true,
  dns_names_available: true,
  service_attribution_available: true,
  events_lost: 0,
  degraded_reason: null,
});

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
    bytes_sent: 1024,
    bytes_recv: 2048,
    tx_bps: 1,
    rx_bps: 2,
    connection_count: 1,
    first_seen_unix_ms: 0,
    last_seen_unix_ms: 1,
    idle_secs: null,
  };
}

describe("EndpointsTable ASN/country columns", () => {
  beforeEach(() => mockOffsetDimensions(420, 1200));
  afterEach(() => restoreOffsetDimensions());

  it("renders the ASN and country of an enriched endpoint", () => {
    render(
      <EndpointsTable
        flows={[
          flow(
            remote({
              geo: { lat: 59.3, lon: 18.0, country_code: "SE", city: "Stockholm" },
              asn: { number: 29518, org: "Bredband2" },
            }),
          ),
        ]}
        availability={availability}
      />,
    );
    expect(screen.getByText("AS29518 (Bredband2)")).toBeInTheDocument();
    expect(screen.getByText("SE")).toBeInTheDocument();
  });

  it("renders 'unknown' - never a blank or zero - when the address was never enriched", () => {
    render(
      <EndpointsTable flows={[flow(remote({ ip: "10.0.0.1" }))]} availability={availability} />,
    );
    // Both the ASN and the country cell.
    expect(screen.getAllByText("unknown")).toHaveLength(2);
    expect(screen.queryByText("AS0")).not.toBeInTheDocument();
  });

  it("shows the AS number alone when the organisation is unknown", () => {
    render(
      <EndpointsTable
        flows={[flow(remote({ asn: { number: 15169, org: null } }))]}
        availability={availability}
      />,
    );
    expect(screen.getByText("AS15169")).toBeInTheDocument();
  });
});
