import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import { mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { describe, expect, it } from "vitest";

import { ThemeProvider } from "../../design";
import InstallsPage from "./index";

function mockInstallsBridge(reply: unknown) {
  mockIPC((cmd) => {
    if (cmd === "pillar_request") return reply;
    return undefined;
  });
}

function renderInstallsPage() {
  const client = new QueryClient();
  const Wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>
      <ThemeProvider>{children}</ThemeProvider>
    </QueryClientProvider>
  );
  return render(<InstallsPage />, { wrapper: Wrapper });
}

describe("InstallsPage degraded (agent-only) state", () => {
  it("shows an agent-required state with the degraded reason when no agent is connected", async () => {
    mockInstallsBridge({ status: "degraded", reason: "installs requires the privileged agent" });
    renderInstallsPage();

    expect(await screen.findByText("Agent required")).toBeInTheDocument();
    expect(await screen.findByText("installs requires the privileged agent")).toBeInTheDocument();
  });

  it("does not render the inventory/timeline tabs while degraded", async () => {
    mockInstallsBridge({ status: "degraded", reason: "installs requires the privileged agent" });
    renderInstallsPage();

    await screen.findByText("Agent required");
    expect(screen.queryByText("Inventory")).not.toBeInTheDocument();
    expect(screen.queryByText("Timeline")).not.toBeInTheDocument();
  });

  it("renders the tabs once the agent reports capabilities", async () => {
    mockInstallsBridge({
      status: "ok",
      source: "agent",
      data: {
        Capabilities: {
          sources: [],
          other_users_visible: false,
          reliability_available: false,
        },
      },
    });
    renderInstallsPage();

    expect(await screen.findByText("Inventory")).toBeInTheDocument();
    expect(screen.getByText("Timeline")).toBeInTheDocument();
  });
});
