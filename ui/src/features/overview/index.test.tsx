import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, render, screen } from "@testing-library/react";
import type { Channel } from "@tauri-apps/api/core";
import { mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { MemoryRouter } from "react-router";
import { describe, expect, it } from "vitest";

import { ThemeProvider } from "../../design";
import OverviewPage from "./index";

interface PillarRequestArgs {
  pillar: string;
  command: unknown;
}

interface PillarSubscribeArgs {
  pillar: string;
  onEvent: Channel<unknown>;
}

type RequestHandler = (command: unknown) => unknown;

/**
 * Mocks the pillar bridge for the overview page: `resources` and `network`
 * are subscription-driven (both served by the in-process fallback per
 * item 2-11), `reachability`/`alerts`/
 * `installs` are one-shot `pillar_request` reads answered by the handlers
 * passed in - mirrors the real bridge shape rather than inventing one.
 */
function mockOverviewBridge(requestHandlers: Partial<Record<string, RequestHandler>>) {
  const channels: Partial<Record<string, Channel<unknown>[]>> = {};
  mockIPC((cmd, args) => {
    if (cmd === "pillar_subscribe") {
      const { pillar, onEvent } = (args ?? {}) as unknown as PillarSubscribeArgs;
      (channels[pillar] ??= []).push(onEvent);
      return channels[pillar]!.length;
    }
    if (cmd === "pillar_unsubscribe") return true;
    if (cmd === "pillar_request") {
      const { pillar, command } = (args ?? {}) as unknown as PillarRequestArgs;
      const handler = requestHandlers[pillar];
      return handler ? handler(command) : { status: "degraded", reason: "not mocked" };
    }
    return undefined;
  });
  const push = (pillar: string, message: unknown) =>
    act(() => {
      const list = channels[pillar];
      (list?.[list.length - 1] as Channel<unknown> | undefined)?.onmessage(message);
    });
  return { push };
}

function renderOverviewPage() {
  const client = new QueryClient();
  const Wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>
      <ThemeProvider>
        <MemoryRouter>{children}</MemoryRouter>
      </ThemeProvider>
    </QueryClientProvider>
  );
  return render(<OverviewPage />, { wrapper: Wrapper });
}

function resourcesSnapshotEvent(totalPct: number, usedGiB: number, totalGiB: number) {
  return {
    kind: "event",
    source: "agent",
    data: {
      Snapshot: {
        ts_unix_ms: 0,
        cpu: { total_pct: totalPct, per_core_pct: [totalPct], frequency_mhz: null },
        memory: {
          total_bytes: totalGiB * 1024 ** 3,
          used_bytes: usedGiB * 1024 ** 3,
          available_bytes: (totalGiB - usedGiB) * 1024 ** 3,
          swap_total_bytes: 0,
          swap_used_bytes: 0,
        },
        disks: [],
        interfaces: [],
        gpus: [],
        top_processes: [],
        system: { uptime_secs: 0, load_average: null },
        pressure: null,
        temperatures: [],
        capabilities: {
          cpu_frequency_available: false,
          disk_io_available: false,
          gpu_available: false,
          per_process_gpu_available: false,
          pressure_available: false,
          load_average_available: false,
          temperatures_available: false,
          smart_available: false,
          cpu_temps_requires: null,
          cpu_temps_action_url: null,
        },
      },
    },
  };
}

function networkLiveEvent(txBps: number, rxBps: number) {
  return {
    kind: "event",
    source: "agent",
    data: {
      Live: {
        ts_unix_ms: 0,
        window_ms: 1000,
        apps: [
          {
            app: {
              app_identity_id: "app-1",
              display_name: "App",
              exe_path: null,
              pid: null,
              services: [],
              systemd_unit: null,
            },
            tx_bps: txBps,
            rx_bps: rxBps,
            bytes_sent: null,
            bytes_recv: null,
            active_flows: 1,
          },
        ],
        flows: [],
        capabilities: {
          mode: "Full",
          byte_counts_available: true,
          all_processes_visible: true,
          dns_names_available: true,
          service_attribution_available: true,
          events_lost: 0,
          degraded_reason: null,
        },
      },
    },
  };
}

const TARGET_BASE = {
  id: "target-1",
  name: "Primary",
  host: "example.com",
  protocol: "Icmp" as const,
  family: "Any" as const,
  strategy: "Classic" as const,
  ping_interval_secs: 5,
  trace_interval_secs: 30,
  ping_count: 5,
  timeout_ms: 1000,
  max_hops: 30,
  thresholds: { consecutive_failures: 3, latency_ms: null, loss_pct: null },
  enabled: true,
  check: null,
};

describe("OverviewPage with the agent connected", () => {
  it("renders live tile values sourced from each pillar's subscription/query", async () => {
    const bridge = mockOverviewBridge({
      reachability: () => ({
        status: "ok",
        source: "agent",
        data: {
          Targets: [
            { target: TARGET_BASE, state: "Up", consecutive_failures: 0, last_run: null },
            { target: TARGET_BASE, state: "Down", consecutive_failures: 2, last_run: null },
          ],
        },
      }),
      alerts: () => ({ status: "ok", source: "agent", data: { Alerts: [] } }),
      installs: () => ({ status: "ok", source: "agent", data: { Events: [] } }),
    });
    renderOverviewPage();

    bridge.push("resources", resourcesSnapshotEvent(55, 8, 16));
    bridge.push("network", networkLiveEvent(1024, 2048));

    expect(await screen.findByText("55%")).toBeInTheDocument();
    // Memory (19-1): short percentage primary, used/total detail beneath it.
    expect(await screen.findByText("50%")).toBeInTheDocument();
    expect(await screen.findByText("8.0 / 16.0 GB")).toBeInTheDocument();
    // Network (19-1): combined throughput primary, up/down split detail beneath it. Bits is the
    // default network rate unit (20-5): 1024 B/s*8 = 8.2 Kbps, 2048 B/s*8 = 16.4 Kbps, combined
    // 3072 B/s*8 = 24.6 Kbps.
    expect(await screen.findByText("24.6 Kbps")).toBeInTheDocument();
    expect(await screen.findByText("↑ 8.2 Kbps / ↓ 16.4 Kbps")).toBeInTheDocument();
    expect(await screen.findByText("1 / 2")).toBeInTheDocument();
  });

  it("links every tile to its pillar page", async () => {
    mockOverviewBridge({
      alerts: () => ({ status: "ok", source: "agent", data: { Alerts: [] } }),
      installs: () => ({ status: "ok", source: "agent", data: { Events: [] } }),
    });
    renderOverviewPage();

    expect((await screen.findByRole("link", { name: /CPU/ })).getAttribute("href")).toBe(
      "/resources",
    );
    expect(screen.getByRole("link", { name: /Memory/ }).getAttribute("href")).toBe("/resources");
    expect(screen.getByRole("link", { name: /Network/ }).getAttribute("href")).toBe("/network");
    expect(screen.getByRole("link", { name: /Reachability/ }).getAttribute("href")).toBe(
      "/reachability",
    );
    expect(screen.getByRole("link", { name: "Go to Alerts" }).getAttribute("href")).toBe("/alerts");
    expect(screen.getByRole("link", { name: "Go to Installs" }).getAttribute("href")).toBe(
      "/installs",
    );
  });

  it("renders the alert's severity and time, not just a bare count", async () => {
    mockOverviewBridge({
      alerts: () => ({
        status: "ok",
        source: "agent",
        data: {
          Alerts: [
            {
              id: 1,
              rule_id: "rule-1",
              severity: "Critical",
              state: "Firing",
              fired_unix_ms: 1_700_000_000_000,
              resolved_unix_ms: null,
              context: { summary: "CPU sustained above 90%", dedup_key: "cpu", details: {} },
              notifications_suppressed: false,
              acknowledged_at_unix_ms: null,
              acknowledged_by: null,
              snoozed_until_unix_ms: null,
            },
          ],
        },
      }),
      installs: () => ({ status: "ok", source: "agent", data: { Events: [] } }),
    });
    renderOverviewPage();

    expect(await screen.findByText("Critical")).toBeInTheDocument();
    expect(await screen.findByText("CPU sustained above 90%")).toBeInTheDocument();
  });

  it("renders 'No recent alerts'/'No recent installs' empty states with no plan references", async () => {
    mockOverviewBridge({
      alerts: () => ({ status: "ok", source: "agent", data: { Alerts: [] } }),
      installs: () => ({ status: "ok", source: "agent", data: { Events: [] } }),
    });
    renderOverviewPage();

    expect(await screen.findByText("No recent alerts")).toBeInTheDocument();
    expect(await screen.findByText("No recent installs")).toBeInTheDocument();
  });
});

describe("OverviewPage without the agent (degraded)", () => {
  it("shows unknown (never 0) tiles with the degraded reason for agent-only pillars", async () => {
    mockOverviewBridge({
      reachability: () => ({
        status: "degraded",
        reason: "reachability targets are managed by the agent",
      }),
      alerts: () => ({ status: "degraded", reason: "alerts requires the privileged agent" }),
      installs: () => ({ status: "degraded", reason: "installs requires the privileged agent" }),
    });
    renderOverviewPage();

    const reachabilityLink = await screen.findByTitle(
      "reachability targets are managed by the agent",
    );
    expect(reachabilityLink.querySelector(".au-stat-card__value")?.textContent).toBe("—");

    expect(await screen.findByText("Alerts unavailable")).toBeInTheDocument();
    expect(await screen.findByText("alerts requires the privileged agent")).toBeInTheDocument();
    expect(await screen.findByText("Installs unavailable")).toBeInTheDocument();
    expect(await screen.findByText("installs requires the privileged agent")).toBeInTheDocument();
  });

  it("still populates the fallback-served resources/network tiles while reachability is degraded", async () => {
    const bridge = mockOverviewBridge({
      reachability: () => ({
        status: "degraded",
        reason: "reachability targets are managed by the agent",
      }),
      alerts: () => ({ status: "degraded", reason: "alerts requires the privileged agent" }),
      installs: () => ({ status: "degraded", reason: "installs requires the privileged agent" }),
    });
    renderOverviewPage();
    bridge.push("resources", resourcesSnapshotEvent(12, 4, 16));

    expect(await screen.findByText("12%")).toBeInTheDocument();
  });
});
