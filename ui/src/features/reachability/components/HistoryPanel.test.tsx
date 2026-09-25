import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen } from "@testing-library/react";
import { mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { describe, expect, it } from "vitest";

import { ThemeProvider } from "../../../design";
import { HistoryPanel } from "./HistoryPanel";

function renderPanel() {
  mockIPC((cmd) =>
    cmd === "pillar_request" ? { status: "degraded", reason: "agent only" } : undefined,
  );

  const client = new QueryClient();
  const Wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>
      <ThemeProvider>{children}</ThemeProvider>
    </QueryClientProvider>
  );
  return render(<HistoryPanel targetId="t-1" targetLabel="edge-router" latestHops={[]} />, {
    wrapper: Wrapper,
  });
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
