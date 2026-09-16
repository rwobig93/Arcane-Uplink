import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import { mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { describe, expect, it } from "vitest";

import { ThemeProvider } from "../../../design";
import { MetricHistoryChart } from "./MetricHistoryChart";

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
