import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { describe, expect, it, vi } from "vitest";

import { ThemeProvider } from "../../../design";
import { AppHistoryChart } from "./AppHistoryChart";

/**
 * jsdom has no `ResizeObserver` - both this component's own width-tracking
 * effect and the shared `TimeSeries`'s resize effect need a stub, the same
 * fake `TimeSeries.test.tsx` uses.
 */
class FakeResizeObserver {
  observe(): void {}
  unobserve(): void {}
  disconnect(): void {}
}
vi.stubGlobal("ResizeObserver", FakeResizeObserver);

/**
 * jsdom has no canvas 2D context - `uplot`'s real constructor needs one, so
 * exercising `TimeSeries` past its `empty` branch (i.e. with real
 * `TrafficHistory` data, which is what the legend-footer test below needs)
 * has to stub it out, the same way `TimeSeries.test.tsx`/`TimelineChart.test.tsx`
 * do. This file never asserts on uPlot's own options, so the stub only needs
 * to not throw.
 */
vi.mock("uplot", () => {
  class MockUPlot {
    static paths = { bars: () => () => {} };
    static pxRatio = 1;
    constructor() {}
    setData(): void {}
    setSize(): void {}
    destroy(): void {}
  }
  return { default: MockUPlot };
});

function renderChart() {
  mockIPC((cmd) =>
    cmd === "pillar_request"
      ? {
          status: "ok",
          source: "agent",
          data: {
            TrafficHistory: {
              app_identity_id: "app-1",
              tx_bps: [{ ts_unix_ms: 1_000, value: 5 }],
              rx_bps: [{ ts_unix_ms: 1_000, value: 3 }],
            },
          },
        }
      : undefined,
  );

  const client = new QueryClient();
  const Wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>
      <ThemeProvider>{children}</ThemeProvider>
    </QueryClientProvider>
  );
  return render(<AppHistoryChart appIdentityId="app-1" appLabel="curl" />, { wrapper: Wrapper });
}

/**
 * Regression test for 14-13 (mirrors 14-14's identical fix on reachability's
 * `HistoryPanel`, `HistoryPanel.test.tsx`): `AppHistoryChart` used to import
 * a local `RangePicker` duplicate (`network.css`'s
 * `.au-network__range-button--active` set only
 * `background: var(--au-color-background-panel)`, the same colour `Panel`
 * already paints, so the active button was invisible even though
 * `aria-pressed` was correct). It now renders 14-3's shared `RangePicker`,
 * whose active state is a distinct `au-range-picker__button--active` class -
 * assert the class, not just `aria-pressed`, since `aria-pressed` alone
 * would not have caught the original bug.
 */
describe("AppHistoryChart range picker", () => {
  it("marks the default range active via the shared RangePicker's visible-state class", () => {
    renderChart();
    const activeButton = screen.getByRole("button", { name: "1h" });
    expect(activeButton).toHaveClass("au-range-picker__button--active");
    expect(activeButton).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByRole("button", { name: "24h" })).not.toHaveClass(
      "au-range-picker__button--active",
    );
  });

  it("moves the active class to the clicked range", () => {
    renderChart();
    fireEvent.click(screen.getByRole("button", { name: "7d" }));

    expect(screen.getByRole("button", { name: "7d" })).toHaveClass(
      "au-range-picker__button--active",
    );
    expect(screen.getByRole("button", { name: "1h" })).not.toHaveClass(
      "au-range-picker__button--active",
    );
  });
});

/**
 * Regression test for the overlap defect this item fixes (plan Context):
 * the up/down legend footer `showLegend` renders (`.au-time-series__footer`,
 * a React sibling of the chart host per 14-6) must land inside `Panel`'s
 * body region, never inside - nor overlapping the DOM position of - the
 * `footer` region holding the `RangePicker`. This is a DOM-structure/
 * prop-level check (jsdom performs no real layout, so it cannot assert pixel
 * positions - see the plan's Step 5 fallback clause); the geometry fix
 * itself lives in 14-6's `TimeSeries` and is covered by that item's own
 * tests (`TimeSeries.test.tsx`'s "renders the React legend footer only when
 * `showLegend` is on, as a sibling of the chart host rather than nested
 * inside it").
 */
describe("AppHistoryChart traffic-history legend placement", () => {
  it("renders the legend footer inside Panel's body, never inside Panel's footer (RangePicker) region", async () => {
    const { container } = renderChart();

    await waitFor(() => expect(container.querySelector(".au-time-series__footer")).not.toBeNull());

    const body = container.querySelector(".au-panel__body") as HTMLElement;
    const panelFooter = container.querySelector(".au-panel__footer") as HTMLElement;
    const legendFooter = container.querySelector(".au-time-series__footer") as HTMLElement;

    expect(body.contains(legendFooter)).toBe(true);
    expect(panelFooter.contains(legendFooter)).toBe(false);
    expect(panelFooter.querySelector(".au-range-picker")).not.toBeNull();
  });
});
