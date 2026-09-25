import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen } from "@testing-library/react";
import { mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { describe, expect, it } from "vitest";

import { ThemeProvider } from "../../../design";
import { IncidentsTab } from "./IncidentsTab";

function renderTab() {
  mockIPC((cmd) =>
    cmd === "pillar_request" ? { status: "degraded", reason: "agent only" } : undefined,
  );

  const client = new QueryClient();
  const Wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>
      <ThemeProvider>{children}</ThemeProvider>
    </QueryClientProvider>
  );
  return render(<IncidentsTab targetId={null} />, { wrapper: Wrapper });
}

/**
 * Regression test for 14-14 (see `HistoryPanel.test.tsx` for the full
 * history of the bug this guards against): `IncidentsTab` was the second,
 * previously-uncounted consumer of the local `RangePicker` duplicate. Now
 * on 14-3's shared component, assert the active button's distinct
 * `au-range-picker__button--active` class - not just `aria-pressed`.
 */
describe("IncidentsTab range picker", () => {
  it("marks the default range active via the shared RangePicker's visible-state class", () => {
    renderTab();
    const activeButton = screen.getByRole("button", { name: "24h" });
    expect(activeButton).toHaveClass("au-range-picker__button--active");
    expect(activeButton).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByRole("button", { name: "1h" })).not.toHaveClass(
      "au-range-picker__button--active",
    );
  });

  it("moves the active class to the clicked range", () => {
    renderTab();
    fireEvent.click(screen.getByRole("button", { name: "30d" }));

    expect(screen.getByRole("button", { name: "30d" })).toHaveClass(
      "au-range-picker__button--active",
    );
    expect(screen.getByRole("button", { name: "24h" })).not.toHaveClass(
      "au-range-picker__button--active",
    );
  });
});
