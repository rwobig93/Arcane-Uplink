import { render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { HopTable } from "./HopTable";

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

// jsdom reports 0 for every element's offsetWidth/offsetHeight (what
// @tanstack/react-virtual reads), which makes it think the scroll viewport
// has zero height and render no rows at all - same fix as
// `ui/src/features/installs/components/InventoryTable.test.tsx`.
const originalOffsetHeight = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "offsetHeight");
const originalOffsetWidth = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "offsetWidth");

function mockViewportHeight(height: number) {
  Object.defineProperty(HTMLElement.prototype, "offsetHeight", {
    configurable: true,
    value: height,
  });
  Object.defineProperty(HTMLElement.prototype, "offsetWidth", { configurable: true, value: 1200 });
}

function restoreViewportHeight() {
  if (originalOffsetHeight) {
    Object.defineProperty(HTMLElement.prototype, "offsetHeight", originalOffsetHeight);
  }
  if (originalOffsetWidth) {
    Object.defineProperty(HTMLElement.prototype, "offsetWidth", originalOffsetWidth);
  }
}

describe("HopTable", () => {
  beforeEach(() => {
    mockViewportHeight(420);
  });

  afterEach(() => {
    restoreViewportHeight();
  });

  it("never renders a null/unknown value as 0", () => {
    render(
      <HopTable
        hops={[
          hop({
            ttl: 4,
            address: null,
            rtt_min_ms: null,
            rtt_avg_ms: null,
            rtt_max_ms: null,
            jitter_ms: null,
            last_rtt_ms: null,
          }),
        ]}
      />,
    );
    expect(screen.getAllByText("unknown").length).toBeGreaterThanOrEqual(1);
    expect(screen.queryByText("0 ms")).not.toBeInTheDocument();
  });

  it("renders known latency values with units", () => {
    render(<HopTable hops={[hop({ rtt_avg_ms: 12.3 })]} />);
    expect(screen.getByText("12.3 ms")).toBeInTheDocument();
  });

  it("renders the mtr-style Last column from the hop's discrete last RTT", () => {
    render(<HopTable hops={[hop({ last_rtt_ms: 7.5, rtt_avg_ms: 2 })]} />);
    expect(screen.getByRole("columnheader", { name: "Last" })).toBeInTheDocument();
    expect(screen.getByText("7.5 ms")).toBeInTheDocument();
  });

  it("renders an unpersisted/unanswered last RTT as unknown, not 0", () => {
    render(
      <HopTable
        hops={[
          hop({
            last_rtt_ms: null,
            // Enriched, so "unknown" below can only be the Last cell.
            enrichment: {
              rdns: null,
              asn: 64500,
              as_name: null,
              country: null,
              lat: null,
              lon: null,
              city: null,
            },
          }),
        ]}
      />,
    );
    expect(screen.getByText("unknown")).toBeInTheDocument();
    expect(screen.queryByText("0.0 ms")).not.toBeInTheDocument();
  });

  it("highlights the row matching the blamed ttl/address", () => {
    render(
      <HopTable
        hops={[hop({ ttl: 3, address: "10.0.0.3" }), hop({ ttl: 4, address: "10.0.0.4" })]}
        blamedTtl={4}
        blamedAddress="10.0.0.4"
      />,
    );
    expect(screen.getByText(/\(blamed\)/)).toBeInTheDocument();
  });

  it("does not highlight any row when nothing is blamed", () => {
    render(<HopTable hops={[hop({ ttl: 3 })]} />);
    expect(screen.queryByText(/\(blamed\)/)).not.toBeInTheDocument();
  });
});
