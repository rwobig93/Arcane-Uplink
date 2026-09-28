import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ThemeProvider } from "../../../design";
import type { TimeSeriesProps } from "../../../design/components/TimeSeries";
import type { generated } from "../../../app/ipc/pillars";
import { emptyTargetForm, targetFormToTarget } from "../lib/targetForm";
import { HistoryPanel } from "./HistoryPanel";

type Command = generated.reachability.Command;
type TargetStatus = generated.reachability.TargetStatus;
type ProbeRun = generated.reachability.ProbeRun;

/**
 * Captures every `TimeSeries` call rather than mounting a real `uplot`
 * instance (jsdom has no canvas 2D context) - same approach as
 * `MetricHistoryChart.test.tsx`. Every other design-system export (Panel,
 * Combobox, RangePicker, ExportButtons, EmptyState) stays real.
 */
const timeSeriesCalls: TimeSeriesProps[] = [];

vi.mock("../../../design", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../../design")>();
  return {
    ...actual,
    TimeSeries: (props: TimeSeriesProps) => {
      timeSeriesCalls.push(props);
      return props.empty ? (
        <div>{props.emptyMessage}</div>
      ) : (
        <div>chart:{props.series[0]?.label}</div>
      );
    },
  };
});

function target(overrides: Partial<generated.reachability.Target> = {}) {
  return {
    ...targetFormToTarget({ ...emptyTargetForm(), name: "edge-router", host: "example.com" }),
    id: "t-1",
    ...overrides,
  };
}

function status(overrides: Partial<TargetStatus> = {}): TargetStatus {
  return {
    target: target(),
    state: "Up",
    consecutive_failures: 0,
    last_run: null,
    ...overrides,
  };
}

afterEach(() => {
  clearMocks();
  timeSeriesCalls.length = 0;
});

function renderPanel(targets: TargetStatus[] = [status()], selectedTargetId: string | null = null) {
  mockIPC((cmd) =>
    cmd === "pillar_request" ? { status: "degraded", reason: "agent only" } : undefined,
  );

  const client = new QueryClient();
  const Wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>
      <ThemeProvider>{children}</ThemeProvider>
    </QueryClientProvider>
  );
  return render(
    <HistoryPanel targets={targets} selectedTargetId={selectedTargetId} onSelectTarget={vi.fn()} />,
    { wrapper: Wrapper },
  );
}

/**
 * Regression test for 14-14: `HistoryPanel` used to import a local
 * `RangePicker` duplicate (`reachability.css`'s
 * `.au-reachability__range-button--active` set only
 * `background: var(--au-color-background-panel)`, the same colour `Panel`
 * already paints, so the active button was invisible even though
 * `aria-pressed` was correct). It now renders 14-3's shared
 * `RangePicker`, whose active state is a distinct
 * `au-range-picker__button--active` class carrying background, border and
 * text-colour changes together - assert the class, not just `aria-pressed`,
 * since `aria-pressed` alone would not have caught the original bug.
 */
describe("HistoryPanel range picker", () => {
  it("marks the default range active via the shared RangePicker's visible-state class", () => {
    renderPanel();
    const activeButton = screen.getByRole("button", { name: "1h" });
    expect(activeButton).toHaveClass("au-range-picker__button--active");
    expect(activeButton).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByRole("button", { name: "24h" })).not.toHaveClass(
      "au-range-picker__button--active",
    );
  });

  it("moves the active class to the clicked range", () => {
    renderPanel();
    fireEvent.click(screen.getByRole("button", { name: "7d" }));

    expect(screen.getByRole("button", { name: "7d" })).toHaveClass(
      "au-range-picker__button--active",
    );
    expect(screen.getByRole("button", { name: "1h" })).not.toHaveClass(
      "au-range-picker__button--active",
    );
  });
});

/** Item 20-10: History used to have no way to pick a target of its own - it
 * only ever showed whatever `selectedTargetId` the Status tab had already
 * set (or an "Select a target on the Status tab" empty state otherwise). */
describe("HistoryPanel target selector", () => {
  it("defaults to the first target and renders a selector with no prior Status selection", () => {
    renderPanel(
      [
        status({ target: target({ id: "t-1", name: "edge-router" }) }),
        status({ target: target({ id: "t-2", name: "core-switch" }) }),
      ],
      null,
    );

    const combobox = screen.getByRole("combobox", { name: "History target" });
    expect(combobox).toHaveValue("edge-router");
    expect(screen.getByText(`History - edge-router`)).toBeInTheDocument();
  });

  it("shows the already-selected target when Status set one", () => {
    renderPanel(
      [
        status({ target: target({ id: "t-1", name: "edge-router" }) }),
        status({ target: target({ id: "t-2", name: "core-switch" }) }),
      ],
      "t-2",
    );

    expect(screen.getByRole("combobox", { name: "History target" })).toHaveValue("core-switch");
    expect(screen.getByText(`History - core-switch`)).toBeInTheDocument();
  });

  it("calls onSelectTarget with the chosen target's id, not display label", () => {
    const onSelectTarget = vi.fn();
    mockIPC((cmd) =>
      cmd === "pillar_request" ? { status: "degraded", reason: "agent only" } : undefined,
    );
    const client = new QueryClient();
    const Wrapper = ({ children }: { children: ReactNode }) => (
      <QueryClientProvider client={client}>
        <ThemeProvider>{children}</ThemeProvider>
      </QueryClientProvider>
    );
    render(
      <HistoryPanel
        targets={[
          status({ target: target({ id: "t-1", name: "edge-router" }) }),
          status({ target: target({ id: "t-2", name: "core-switch" }) }),
        ]}
        selectedTargetId="t-1"
        onSelectTarget={onSelectTarget}
      />,
      { wrapper: Wrapper },
    );

    const combobox = screen.getByRole("combobox", { name: "History target" });
    fireEvent.change(combobox, { target: { value: "core-switch" } });
    fireEvent.keyDown(combobox, { key: "Enter" });

    expect(onSelectTarget).toHaveBeenCalledWith("t-2");
  });

  it("shows a 'no targets' empty state instead of crashing when the list is empty", () => {
    renderPanel([], null);
    expect(screen.getByText("No targets configured")).toBeInTheDocument();
    expect(screen.queryByRole("combobox", { name: "History target" })).not.toBeInTheDocument();
  });
});

/**
 * Item 20-10's `runsHistory.ts` audit: `lossHistoryFromRuns` reshapes every
 * `Runs` entry's `ping.loss_pct` (a plain, never-null field), unlike the
 * agent-computed `LatencyHistory` series which omits any run with no RTT
 * (`probes.rs`'s `latency_ms IS NOT NULL`) - so a run with 100% loss and no
 * RTT still contributes a loss-chart point even though it contributes
 * nothing to the RTT chart. No defect found in the reshaping itself; this
 * proves the "loss chart still populates" behaviour end to end through
 * `HistoryPanel`, not just through the pure function in isolation
 * (`lib/runsHistory.test.ts` covers the pure function itself).
 */
describe("HistoryPanel loss chart with the runsHistory audit (20-10)", () => {
  function failedRun(startedUnixMs: number): ProbeRun {
    return {
      target_id: "t-1",
      started_unix_ms: startedUnixMs,
      finished_unix_ms: startedUnixMs + 1000,
      resolved_address: null,
      protocol: "Icmp",
      mode: "Privileged",
      ping: {
        sent: 10,
        received: 0,
        loss_pct: 100,
        rtt_min_ms: null,
        rtt_avg_ms: null,
        rtt_max_ms: null,
        jitter_ms: null,
      },
      hops: [],
      destination_reached: false,
      failure: { kind: "Timeout", message: "no reply" },
    };
  }

  it("populates the loss chart from Runs even when every run in range failed (no RTT)", async () => {
    mockIPC((cmd, rawArgs) => {
      if (cmd !== "pillar_request") return undefined;
      const args = rawArgs as { pillar: string; command: Command };
      if (args.pillar !== "reachability") return { status: "degraded", reason: "not mocked" };
      const command = args.command;
      if (typeof command === "object" && command && "Read" in command) {
        const read = command.Read;
        if (typeof read === "object" && read && "Runs" in read) {
          return {
            status: "ok",
            source: "agent",
            data: { Runs: [failedRun(1_000), failedRun(2_000)] },
          };
        }
        if (typeof read === "object" && read && "LatencyHistory" in read) {
          // Mirrors `probes.rs`'s real behaviour: no RTT anywhere in range
          // means the RTT series has nothing to return, degraded is not the
          // right shape here so an empty ok response is used instead.
          return { status: "ok", source: "agent", data: { LatencyHistory: [] } };
        }
      }
      return { status: "degraded", reason: "not mocked" };
    });

    const client = new QueryClient();
    const Wrapper = ({ children }: { children: ReactNode }) => (
      <QueryClientProvider client={client}>
        <ThemeProvider>{children}</ThemeProvider>
      </QueryClientProvider>
    );
    render(<HistoryPanel targets={[status()]} selectedTargetId="t-1" onSelectTarget={vi.fn()} />, {
      wrapper: Wrapper,
    });

    await waitFor(() => {
      const lossCalls = timeSeriesCalls.filter((call) => call.series[0]?.label === "Loss %");
      expect(lossCalls.length).toBeGreaterThan(0);
      const latest = lossCalls[lossCalls.length - 1];
      expect(latest.empty).toBe(false);
      expect(latest.data[1]).toEqual([100, 100]);
    });
  });
});
