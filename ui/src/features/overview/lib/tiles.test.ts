import { describe, expect, it } from "vitest";

import type { generated, PillarState } from "../../../app/ipc/pillars";
import { cpuTile, memoryTile, networkTile, reachabilityTile } from "./tiles";

type ResourceSnapshot = generated.resources.ResourceSnapshot;
type LiveView = generated.network.LiveView;
type AppTraffic = generated.network.AppTraffic;
type TargetStatus = generated.reachability.TargetStatus;
type TargetState = generated.reachability.TargetState;

const IDLE: Pick<
  PillarState<unknown>,
  "loading" | "error" | "degraded" | "source" | "receivedAtMs"
> = {
  loading: false,
  error: null,
  degraded: null,
  source: "agent",
  receivedAtMs: null,
};

function state<T>(data: T | null, overrides: Partial<PillarState<T>> = {}): PillarState<T> {
  return { ...IDLE, data, ...overrides };
}

function snapshot(overrides: Partial<ResourceSnapshot> = {}): ResourceSnapshot {
  return {
    ts_unix_ms: 0,
    cpu: { total_pct: 42, per_core_pct: [42], frequency_mhz: null },
    memory: {
      total_bytes: 16 * 1024 ** 3,
      used_bytes: 8 * 1024 ** 3,
      available_bytes: 8 * 1024 ** 3,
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
    ...overrides,
  };
}

function appTraffic(overrides: Partial<AppTraffic> = {}): AppTraffic {
  return {
    app: {
      app_identity_id: "app-1",
      display_name: "App",
      exe_path: null,
      pid: null,
      services: [],
      systemd_unit: null,
    },
    tx_bps: 1024,
    rx_bps: 2048,
    bytes_sent: null,
    bytes_recv: null,
    active_flows: 0,
    ...overrides,
  };
}

function liveView(apps: AppTraffic[]): LiveView {
  return {
    ts_unix_ms: 0,
    window_ms: 1000,
    apps,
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
  };
}

function targetStatus(
  targetState: TargetState,
  overrides: Partial<TargetStatus> = {},
): TargetStatus {
  return {
    target: {
      id: "target-1",
      name: "Target",
      host: "example.com",
      protocol: "Icmp",
      family: "Any",
      strategy: "Classic",
      ping_interval_secs: 5,
      trace_interval_secs: 30,
      ping_count: 5,
      timeout_ms: 1000,
      max_hops: 30,
      thresholds: { consecutive_failures: 3, latency_ms: null, loss_pct: null },
      enabled: true,
      check: null,
    },
    state: targetState,
    consecutive_failures: 0,
    last_run: null,
    ...overrides,
  };
}

describe("cpuTile", () => {
  it("renders the live CPU percentage and a tone from the threshold", () => {
    expect(
      cpuTile(state(snapshot({ cpu: { total_pct: 95, per_core_pct: [95], frequency_mhz: null } }))),
    ).toMatchObject({
      value: "95%",
      status: "danger",
    });
  });

  it("renders unknown (never 0) with the degraded reason while there is no agent", () => {
    expect(
      cpuTile(state<ResourceSnapshot>(null, { degraded: { reason: "no privileged agent" } })),
    ).toMatchObject({ value: undefined, reason: "no privileged agent" });
  });
});

describe("memoryTile", () => {
  it("renders a short percentage as the primary value, like CPU, with used/total in GB as the detail", () => {
    const view = memoryTile(state(snapshot()));
    expect(view.value).toBe("50%");
    expect(view.detail).toBe("8.0 / 16.0 GB");
    expect(view.status).toBe("success");
  });

  it("renders unknown when the snapshot has no reported total", () => {
    const view = memoryTile(
      state(
        snapshot({
          memory: {
            total_bytes: 0,
            used_bytes: 0,
            available_bytes: 0,
            swap_total_bytes: 0,
            swap_used_bytes: 0,
          },
        }),
        { loading: true },
      ),
    );
    expect(view.value).toBeUndefined();
    expect(view.reason).toBe("loading live data");
  });
});

describe("networkTile", () => {
  it("renders a single combined throughput as the primary value, with the up/down split as the detail", () => {
    const view = networkTile(
      state(
        liveView([
          appTraffic({ tx_bps: 1024, rx_bps: 2048 }),
          appTraffic({ tx_bps: 1024, rx_bps: 0 }),
        ]),
      ),
    );
    // tx totals 2048 B/s, rx totals 2048 B/s, combined 4096 B/s - bits is the default network
    // rate unit (20-5): 2048*8 = 16,384 bits/s = 16.4 Kbps; 4096*8 = 32,768 bits/s = 32.8 Kbps.
    expect(view.value).toBe("32.8 Kbps");
    expect(view.detail).toBe("↑ 16.4 Kbps / ↓ 16.4 Kbps");
  });

  it("renders a real 0.0 Mbps when there are simply no apps", () => {
    const view = networkTile(state(liveView([])));
    expect(view.value).toBe("0.0 Mbps");
    expect(view.detail).toBe("↑ 0.0 Mbps / ↓ 0.0 Mbps");
  });

  it("renders unknown (never 0) when no app reports a direction", () => {
    const view = networkTile(state(liveView([appTraffic({ tx_bps: null, rx_bps: null })])));
    expect(view.value).toBeUndefined();
  });

  it("renders unknown while the subscription has no data yet", () => {
    const view = networkTile(state<LiveView>(null, { loading: true }));
    expect(view.value).toBeUndefined();
    expect(view.reason).toBe("loading live data");
  });
});

describe("reachabilityTile", () => {
  it("counts targets up out of the total", () => {
    const view = reachabilityTile(
      state([targetStatus("Up"), targetStatus("Up"), targetStatus("Down")]),
    );
    expect(view.value).toBe("2 / 3");
  });

  it("tones by the worst current status (Down beats Degraded/Unknown/Up)", () => {
    const view = reachabilityTile(
      state([targetStatus("Up"), targetStatus("Degraded"), targetStatus("Down")]),
    );
    expect(view.status).toBe("danger");
  });

  it("renders 0 / 0 (a real count, not unknown) when no targets are configured", () => {
    const view = reachabilityTile(state<TargetStatus[]>([]));
    expect(view.value).toBe("0 / 0");
  });

  it("renders unknown with the degraded reason without the agent", () => {
    const view = reachabilityTile(
      state<TargetStatus[]>(null, {
        degraded: { reason: "reachability targets are managed by the agent" },
      }),
    );
    expect(view.value).toBeUndefined();
    expect(view.reason).toBe("reachability targets are managed by the agent");
  });
});
