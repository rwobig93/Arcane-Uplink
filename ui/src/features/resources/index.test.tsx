import { render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { ThemeProvider } from "../../design";
import ResourcesPage from "./index";

/**
 * Item 14-11 defect 2: `LastUpdated` must sit in a header-right slot next to
 * the `<h1>`, fed by `useResourceSnapshot`'s `receivedAtMs`/`ts_unix_ms`
 * (14-4's client-receive-time-primary, server-timestamp-in-tooltip
 * convention) - not a bespoke timestamp source. Both hooks index.tsx calls
 * directly are mocked so this stays scoped to header wiring, mirroring how
 * `OverviewHud.test.tsx`/`CpuHeatmap.test.tsx` isolate their own units.
 */
vi.mock("./hooks/useResourceSnapshot", () => ({
  useResourceSnapshot: () => ({
    loading: false,
    error: null,
    degraded: null,
    data: null,
    source: null,
    receivedAtMs: 1_700_000_000_000,
  }),
}));

vi.mock("./hooks/useProcessList", () => ({
  useProcessList: () => ({
    loading: false,
    error: null,
    degraded: null,
    data: null,
    source: null,
    receivedAtMs: null,
    refetch: () => Promise.resolve(),
  }),
}));

function renderPage() {
  return render(
    <ThemeProvider>
      <ResourcesPage />
    </ThemeProvider>,
  );
}

describe("ResourcesPage header", () => {
  it("renders LastUpdated next to the heading, fed by the live snapshot's receivedAtMs", () => {
    renderPage();
    const heading = screen.getByRole("heading", { name: "Resources" });
    const lastUpdated = heading.parentElement?.querySelector(".au-last-updated");
    expect(lastUpdated).not.toBeNull();
    expect(lastUpdated?.getAttribute("title")).toMatch(/Received at/);
  });
});
