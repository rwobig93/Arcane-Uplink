import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import { mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ThemeProvider } from "../../../design";
import type { TimeSeriesProps } from "../../../design/components/TimeSeries";
import { formatResourceHistoryValue } from "../lib/metricUnits";
import { MetricHistoryChart } from "./MetricHistoryChart";

/**
 * Item 14-11 defect 4: `MetricHistoryChart` must pass `showLegend`/`height` through to
 * `TimeSeries` (omitting them silently drops both the legend footer and the hover cursor - see
 * `TimeSeries`'s own `showLegend`-gates-`cursor` history before 14-6). Mocking `TimeSeries` here
 * (rather than `uplot`, as the heavier chart tests do) captures the exact props this component
 * hands it, while still rendering `emptyMessage`/the series label so the existing degraded-mode
 * assertions below keep working unmodified.
 */
const timeSeriesCalls: TimeSeriesProps[] = [];

vi.mock("../../../design", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../../design")>();
  return {
    ...actual,
    TimeSeries: (props: TimeSeriesProps) => {
      timeSeriesCalls.push(props);
      // Only renders the empty message (matching the real component's only always-visible text) -
      // the success path renders nothing here so it can't collide with `Panel`'s own title text.
      return props.empty ? <div>{props.emptyMessage}</div> : null;
    },
  };
});

afterEach(() => {
  timeSeriesCalls.length = 0;
});

function renderChart() {
  const client = new QueryClient();
  const Wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>
      <ThemeProvider>{children}</ThemeProvider>
    </QueryClientProvider>
  );
  return render(
    <MetricHistoryChart
      title="CPU total"
      seriesKey={{ metric: "CpuTotalPct", instance: null }}
      range="1h"
    />,
    { wrapper: Wrapper },
  );
}

describe("MetricHistoryChart degraded-mode rendering", () => {
  it("shows the degraded reason instead of an empty chart when History is degraded", async () => {
    mockIPC((cmd) =>
      cmd === "pillar_request"
        ? { status: "degraded", reason: "history is recorded by the agent" }
        : undefined,
    );
    renderChart();
    expect(await screen.findByText("history is recorded by the agent")).toBeInTheDocument();
  });

  it("renders the chart host once History succeeds, not the degraded message", async () => {
    mockIPC((cmd) =>
      cmd === "pillar_request"
        ? {
            status: "ok",
            source: "agent",
            data: {
              History: {
                key: { metric: "CpuTotalPct", instance: null },
                points: [
                  { ts_unix_ms: 0, value: 10 },
                  { ts_unix_ms: 1000, value: 20 },
                ],
              },
            },
          }
        : undefined,
    );
    renderChart();
    await screen.findByText("CPU total");
    expect(screen.queryByText("history is recorded by the agent")).not.toBeInTheDocument();
  });
});

describe("MetricHistoryChart legend/sizing props", () => {
  it("passes showLegend and a height={120} plot area to TimeSeries", async () => {
    mockIPC((cmd) =>
      cmd === "pillar_request"
        ? { status: "degraded", reason: "history is recorded by the agent" }
        : undefined,
    );
    renderChart();
    await screen.findByText("history is recorded by the agent");

    expect(timeSeriesCalls.length).toBeGreaterThan(0);
    const lastCall = timeSeriesCalls[timeSeriesCalls.length - 1];
    expect(lastCall.showLegend).toBe(true);
    expect(lastCall.height).toBe(120);
  });

  it("passes the resources-local formatResourceHistoryValue as TimeSeries's formatValue (item 17-10)", async () => {
    mockIPC((cmd) =>
      cmd === "pillar_request"
        ? { status: "degraded", reason: "history is recorded by the agent" }
        : undefined,
    );
    renderChart();
    await screen.findByText("history is recorded by the agent");

    const lastCall = timeSeriesCalls[timeSeriesCalls.length - 1];
    expect(lastCall.formatValue).toBe(formatResourceHistoryValue);
  });
});
