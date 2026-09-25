import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import { mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it } from "vitest";

import { ThemeProvider } from "../../../design";
import { mockOffsetDimensions, restoreOffsetDimensions } from "../../../test/mockOffsetDimensions";
import { InventoryPanel } from "./InventoryPanel";

function renderPanel() {
  const client = new QueryClient();
  const Wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>
      <ThemeProvider>{children}</ThemeProvider>
    </QueryClientProvider>
  );
  return render(<InventoryPanel />, { wrapper: Wrapper });
}

describe("InventoryPanel loading state", () => {
  it("shows a table-row-shaped skeleton, not bare loading text, while inventory is still loading", () => {
    // Never resolves for the life of this test, so `inventory.data` stays
    // `null` with no error - the loading branch (14-12).
    mockIPC(() => new Promise(() => {}));
    renderPanel();

    expect(screen.getByLabelText("Loading inventory")).toBeInTheDocument();
    expect(screen.queryByText("Loading inventory...")).not.toBeInTheDocument();
  });
});

describe("InventoryPanel error state", () => {
  it("shows the failure EmptyState, not the skeleton, when the inventory request errors", async () => {
    // Reject only the pillar request itself - rejecting every invoke
    // (including the event-plugin `listen()` call `usePillarQuery` makes for
    // mode-change refetches) surfaces as an unrelated unhandled rejection.
    mockIPC((cmd) =>
      cmd === "pillar_request" ? Promise.reject({ kind: "notConnected" }) : undefined,
    );
    renderPanel();

    expect(await screen.findByText("Failed to load inventory")).toBeInTheDocument();
    expect(screen.queryByLabelText("Loading inventory")).not.toBeInTheDocument();
  });
});

describe("InventoryPanel loaded state", () => {
  // `InventoryTable`'s virtualised rows need a non-zero scroll-viewport
  // height to render anything at all in jsdom, which never performs real
  // layout - see `mockOffsetDimensions`'s own doc comment.
  afterEach(() => {
    restoreOffsetDimensions();
  });

  it("renders the inventory table once the agent replies", async () => {
    mockOffsetDimensions(480, 800);
    mockIPC((cmd) => {
      if (cmd !== "pillar_request") return undefined;
      return {
        status: "ok",
        source: "agent",
        data: {
          Inventory: [
            {
              key: "widget",
              name: "Widget",
              version: "1.0.0",
              publisher: "Acme",
              source: "Dpkg",
              attributions: [],
              scope: "System",
              install_location: null,
              installed_at_unix_ms: null,
              managed: true,
              hidden: false,
              app_identity_id: null,
              extra: {},
              size_bytes: null,
              last_updated_unix_ms: null,
            },
          ],
        },
      };
    });
    renderPanel();

    expect(await screen.findByText("Widget")).toBeInTheDocument();
    expect(screen.queryByLabelText("Loading inventory")).not.toBeInTheDocument();
  });
});
