import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, render, screen } from "@testing-library/react";
import type { Channel } from "@tauri-apps/api/core";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ThemeProvider } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { PathAndHops } from "./PathAndHops";

type ProbeRun = generated.reachability.ProbeRun;
type HopStat = generated.reachability.HopStat;

// Keeps this test to what item 20-10 is actually proving (the seed reaching
// `PathAndHopsForTarget`'s render decision) rather than re-testing
// `HopTable`'s own virtualised rendering (`HopTable.test.tsx`) or pulling in
// the real `@xyflow/react`-backed `PathGraph`.
vi.mock("./HopTable", () => ({
  HopTable: ({ hops }: { hops: HopStat[] }) => (
    <div data-testid="hop-table">{hops.length} hops</div>
  ),
}));
vi.mock("./PathGraph", () => ({
  PathGraph: () => <div data-testid="path-graph" />,
}));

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

function probeRun(overrides: Partial<ProbeRun> = {}): ProbeRun {
  return {
    target_id: "t-1",
    started_unix_ms: 1_000,
    finished_unix_ms: 2_000,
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
    hops: [hop()],
    destination_reached: true,
    failure: null,
    ...overrides,
  };
}

afterEach(() => {
  clearMocks();
});

/**
 * Never resolves any live `Runs` event (mirrors the real gap between mount
 * and the agent's first probe cycle) - `pillar_subscribe` acks with an id
 * but no message channel callback ever fires, matching `PillarClient`'s
 * real subscribe/message split.
 */
function renderWithSeed(seedRun: ProbeRun | null) {
  mockIPC((cmd) => {
    if (cmd === "pillar_request") return { status: "degraded", reason: "agent only" };
    if (cmd === "pillar_subscribe") return 1;
    if (cmd === "pillar_unsubscribe") return true;
    return undefined;
  });

  const client = new QueryClient();
  const Wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>
      <ThemeProvider>{children}</ThemeProvider>
    </QueryClientProvider>
  );
  return render(<PathAndHops targetId="t-1" targetLabel="edge-router" seedRun={seedRun} />, {
    wrapper: Wrapper,
  });
}

/**
 * Item 20-10: `PathAndHops`/`useLatestRun` used to rely solely on the live
 * `Runs` subscription with no seed, so it showed "No trace data yet" (or
 * "Loading...", pre first message) until the agent's next probe cycle even
 * though `TargetStatus.last_run` was already in hand from the targets list.
 */
describe("PathAndHops seeding from the last known run (20-10)", () => {
  it("renders hops from the seed before any live subscription event arrives", async () => {
    renderWithSeed(probeRun({ hops: [hop({ ttl: 1 }), hop({ ttl: 2 })] }));

    expect(await screen.findByTestId("hop-table")).toHaveTextContent("2 hops");
    expect(await screen.findByTestId("path-graph")).toBeInTheDocument();
    expect(screen.queryByText("No trace data yet")).not.toBeInTheDocument();
    expect(screen.queryByText("Loading...")).not.toBeInTheDocument();
  });

  it("still shows the loading state with no seed and no live event (unchanged baseline)", () => {
    renderWithSeed(null);

    expect(screen.getByText("Loading...")).toBeInTheDocument();
    expect(screen.queryByTestId("hop-table")).not.toBeInTheDocument();
  });

  it("a live event (even with fewer hops) overrides the seed rather than being masked by it", async () => {
    // Mirrors `usePillarSubscription.test.tsx`'s own bridge helper: capture the
    // `Channel` the hook hands `pillar_subscribe` and call `onmessage` on it
    // directly, rather than guessing at the wire shape. `PathAndHops` also
    // opens an `Events` subscription (via `useIncidentContext`), so channels
    // are keyed by topic rather than assumed to be the last one opened.
    const channelsByTopic = new Map<string, Channel<unknown>>();
    mockIPC((cmd, rawArgs) => {
      const payload = (rawArgs ?? {}) as Record<string, unknown>;
      if (cmd === "pillar_request") return { status: "degraded", reason: "agent only" };
      if (cmd === "pillar_subscribe") {
        channelsByTopic.set(JSON.stringify(payload.topic), payload.onEvent as Channel<unknown>);
        return channelsByTopic.size;
      }
      if (cmd === "pillar_unsubscribe") return true;
      return undefined;
    });

    const client = new QueryClient();
    const Wrapper = ({ children }: { children: ReactNode }) => (
      <QueryClientProvider client={client}>
        <ThemeProvider>{children}</ThemeProvider>
      </QueryClientProvider>
    );
    render(
      <PathAndHops
        targetId="t-1"
        targetLabel="edge-router"
        seedRun={probeRun({ hops: [hop({ ttl: 1 }), hop({ ttl: 2 })] })}
      />,
      { wrapper: Wrapper },
    );
    expect(await screen.findByTestId("hop-table")).toHaveTextContent("2 hops");

    const runsChannel = channelsByTopic.get(JSON.stringify({ Runs: { target_id: "t-1" } }));
    expect(runsChannel).toBeDefined();
    act(() => {
      runsChannel?.onmessage({
        kind: "event",
        source: "agent",
        data: { Run: probeRun({ hops: [hop({ ttl: 1 })] }) },
      });
    });

    expect(await screen.findByTestId("hop-table")).toHaveTextContent("1 hops");
  });
});

/**
 * Item 20-11: the hop table and path graph read `ReadCommand::RollingHops`
 * (the analyzer's window of recent traced runs) rather than only the latest
 * run's own hops, and fall back to the latest run when that window is still
 * empty.
 */
describe("PathAndHops rolling hop statistics (20-11)", () => {
  it("renders the rolling window instead of the latest run's raw hops once it has data", async () => {
    mockIPC((cmd, rawArgs) => {
      const payload = (rawArgs ?? {}) as Record<string, unknown>;
      if (cmd === "pillar_request") {
        const command = payload.command as { Read?: unknown };
        if (
          command?.Read &&
          typeof command.Read === "object" &&
          "RollingHops" in (command.Read as object)
        ) {
          return {
            status: "ok",
            source: "agent",
            data: { RollingHops: [hop({ ttl: 1 }), hop({ ttl: 2 }), hop({ ttl: 3 })] },
          };
        }
        return { status: "degraded", reason: "agent only" };
      }
      if (cmd === "pillar_subscribe") return 1;
      if (cmd === "pillar_unsubscribe") return true;
      return undefined;
    });

    const client = new QueryClient();
    const Wrapper = ({ children }: { children: ReactNode }) => (
      <QueryClientProvider client={client}>
        <ThemeProvider>{children}</ThemeProvider>
      </QueryClientProvider>
    );
    render(
      <PathAndHops
        targetId="t-1"
        targetLabel="edge-router"
        seedRun={probeRun({ hops: [hop({ ttl: 1 })] })}
      />,
      { wrapper: Wrapper },
    );

    // Seeded from the latest run's single hop, but the rolling window (3
    // hops) supersedes it once the `RollingHops` query resolves.
    expect(await screen.findByText("3 hops")).toBeInTheDocument();
  });

  it("falls back to the latest run's hops while the rolling window is still empty", async () => {
    renderWithSeed(probeRun({ hops: [hop({ ttl: 1 }), hop({ ttl: 2 })] }));

    // `renderWithSeed` reports every `pillar_request` as degraded, so the
    // rolling window never resolves and the seed's own hops keep showing.
    expect(await screen.findByTestId("hop-table")).toHaveTextContent("2 hops");
  });
});
