import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ThemeProvider } from "../../design";
import { ClearCacheSection } from "./ClearCacheSection";

function renderSection() {
  return render(
    <ThemeProvider>
      <ClearCacheSection />
    </ThemeProvider>,
  );
}

/** Answers `ui_storage_request_reset`, and records every call's reason. */
function mockHost({ reject = false }: { reject?: boolean } = {}) {
  const requests = vi.fn();
  mockIPC((cmd, args) => {
    if (cmd !== "ui_storage_request_reset") return undefined;
    requests((args as { reason: string }).reason);
    if (reject) return Promise.reject(new Error("could not reach the host"));
    return {
      durability: "durable",
      detail: null,
      storePath: null,
      resetPending: true,
      resetApplied: false,
      movedTo: null,
      resetReason: "userRequested",
    };
  });
  return requests;
}

afterEach(() => {
  clearMocks();
});

describe("ClearCacheSection", () => {
  it("does not invoke anything on its own - only opens the confirm", () => {
    const requests = mockHost();
    renderSection();

    fireEvent.click(screen.getByRole("button", { name: "Clear cache" }));

    expect(requests).not.toHaveBeenCalled();
    expect(screen.getByRole("dialog")).toBeInTheDocument();
  });

  it("invokes nothing when cancelled", () => {
    const requests = mockHost();
    renderSection();

    fireEvent.click(screen.getByRole("button", { name: "Clear cache" }));
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));

    expect(requests).not.toHaveBeenCalled();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("states the restart requirement in the confirm copy", () => {
    mockHost();
    renderSection();

    fireEvent.click(screen.getByRole("button", { name: "Clear cache" }));
    const dialog = screen.getByRole("dialog");

    expect(within(dialog).getByText(/next time you start Arcane Uplink/i)).toBeInTheDocument();
    expect(
      within(dialog).getByText(/theme, widget layout and tile configuration/i),
    ).toBeInTheDocument();
    expect(within(dialog).getByText(/nothing is deleted/i)).toBeInTheDocument();
  });

  it("confirming invokes the reset with reason userRequested, exactly once", async () => {
    const requests = mockHost();
    renderSection();

    fireEvent.click(screen.getByRole("button", { name: "Clear cache" }));
    const dialog = screen.getByRole("dialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "Clear cache" }));

    await waitFor(() => expect(requests).toHaveBeenCalledTimes(1));
    expect(requests).toHaveBeenCalledWith("userRequested");
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(await screen.findByText("Cache will be cleared")).toBeInTheDocument();
  });

  it("renders a visible error and no success state when the request is rejected", async () => {
    mockHost({ reject: true });
    renderSection();

    fireEvent.click(screen.getByRole("button", { name: "Clear cache" }));
    const dialog = screen.getByRole("dialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "Clear cache" }));

    expect(await screen.findByText("could not reach the host")).toBeInTheDocument();
    expect(screen.getByText("Failed")).toBeInTheDocument();
    expect(screen.queryByText("Cache will be cleared")).not.toBeInTheDocument();
  });
});
