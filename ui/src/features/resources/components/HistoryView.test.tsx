import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import { mockIPC } from "@tauri-apps/api/mocks";
import type { ReactNode } from "react";
import { describe, expect, it } from "vitest";

import { ThemeProvider } from "../../../design";
import { HistoryView } from "./HistoryView";

function renderHistoryView() {
  const client = new QueryClient();
  const Wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>
      <ThemeProvider>{children}</ThemeProvider>
    </QueryClientProvider>
  );
  return render(<HistoryView />, { wrapper: Wrapper });
}

describe("HistoryView degraded-mode rendering", () => {
  it("shows the degraded reason instead of an empty chart grid when ListSeries is degraded", async () => {
    mockIPC((cmd) =>
      cmd === "pillar_request"
        ? { status: "degraded", reason: "history is recorded by the agent" }
        : undefined,
    );
    renderHistoryView();
    expect(await screen.findByText("History unavailable")).toBeInTheDocument();
    expect(screen.getByText("history is recorded by the agent")).toBeInTheDocument();
  });

  it("shows an empty state, not an error, when the store has no series metadata yet", async () => {
    mockIPC((cmd) =>
      cmd === "pillar_request"
        ? { status: "ok", source: "agent", data: { Series: [] } }
        : undefined,
    );
    renderHistoryView();
    expect(await screen.findByText("No metrics reported yet")).toBeInTheDocument();
  });
});
