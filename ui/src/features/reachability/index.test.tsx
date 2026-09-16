import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen } from "@testing-library/react";
import { mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { describe, expect, it } from "vitest";

import { ThemeProvider } from "../../design";
import ReachabilityPage from "./index";

interface PillarRequestArgs {
  pillar: string;
  command: unknown;
}

/**
 * Mocks the pillar bridge in fallback/degraded mode: `Capabilities` is the
 * only reachability read the fallback serves (plan Corrections), every
 * other read is `degraded`, and `Configure`/subscriptions are likewise
 * unavailable - mirrors `temp/finished/2-11-ui-pillar-bridge.md`'s actual
 * fallback behaviour rather than inventing a different shape.
 */
function mockDegradedReachabilityBridge() {
  mockIPC((cmd, args) => {
    if (cmd === "pillar_request") {
      const { pillar, command } = (args ?? {}) as unknown as PillarRequestArgs;
      if (pillar !== "reachability") return { status: "degraded", reason: "not mocked" };
      if (
        command === "Capabilities" ||
        (typeof command === "object" &&
          command &&
          "Read" in command &&
          command.Read === "Capabilities")
      ) {
        return {
          status: "ok",
          source: "fallback",
          data: {
            Capabilities: {
              mode: "Degraded",
              probe_modes_available: {
                icmp: true,
                tcp: false,
                udp: false,
                trace: false,
                ecmp_strategies: false,
              },
              degraded_reason: "no privileged agent connected",
            },
          },
        };
      }
      return { status: "degraded", reason: "reachability requires the privileged agent" };
    }
    if (cmd === "pillar_subscribe") return 1;
    if (cmd === "pillar_unsubscribe") return true;
    return undefined;
  });
}

function renderReachabilityPage() {
  const client = new QueryClient();
  const Wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>
      <ThemeProvider>{children}</ThemeProvider>
    </QueryClientProvider>
  );
  return render(<ReachabilityPage />, { wrapper: Wrapper });
}

describe("ReachabilityPage degraded-mode rendering", () => {
  it("shows the ICMP-only banner from ReachabilityCapabilities when the agent is degraded", async () => {
    mockDegradedReachabilityBridge();
    renderReachabilityPage();
    expect(await screen.findByText(/ICMP only/)).toBeInTheDocument();
    expect(await screen.findByText(/no privileged agent connected/)).toBeInTheDocument();
  });

  it("shows the degraded reason instead of an empty status board when Targets is agent-only", async () => {
    mockDegradedReachabilityBridge();
    renderReachabilityPage();
    expect(await screen.findByText("Reachability requires the agent")).toBeInTheDocument();
    expect(
      await screen.findByText("reachability requires the privileged agent"),
    ).toBeInTheDocument();
  });

  it("shows the degraded reason on the target manager instead of allowing a silent CRUD failure", async () => {
    mockDegradedReachabilityBridge();
    renderReachabilityPage();
    const targetsTab = await screen.findByRole("tab", { name: "Targets" });
    fireEvent.click(targetsTab);
    expect(await screen.findByText("Target management requires the agent")).toBeInTheDocument();
  });
});
