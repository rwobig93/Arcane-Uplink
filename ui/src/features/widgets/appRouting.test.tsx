import { render, screen } from "@testing-library/react";
import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { describe, expect, it, vi } from "vitest";

/**
 * `App.tsx` builds its browser router at import time, so each case sets the
 * URL first and imports a fresh module graph.
 */
async function renderAppAt(path: string) {
  window.history.pushState({}, "", path);
  vi.resetModules();
  const { default: App } = await import("../../App");
  return render(<App />);
}

describe("widget routes in the app", () => {
  it("serves /widget/:id outside the app shell", async () => {
    mockWindows("widget-w1");
    mockIPC((cmd) => {
      if (cmd === "widget_get") {
        return {
          id: "w1",
          kind: "compact-horizontal",
          mode: "window",
          effectiveMode: "window",
          modeNote: null,
          open: true,
          geometry: { x: null, y: null, width: 320, height: 64 },
          settings: null,
        };
      }
      // The feed replay (`widgets_feed_latest`) is a list of messages.
      if (cmd === "widgets_feed_latest") return [];
      return null;
    });
    await renderAppAt("/widget/w1");
    expect(await screen.findByText("CPU")).toBeInTheDocument();
    expect(screen.queryByRole("navigation", { name: "Primary" })).toBeNull();
  });

  it("links the Widgets page from the sidebar", async () => {
    mockIPC((cmd) => {
      if (cmd === "widgets_list") {
        return { keepOpenWhenMainClosed: true, hidden: false, widgets: [], modes: [] };
      }
      if (cmd === "ipc_connection_status") {
        return { state: "disconnected", lastError: null, retryInMs: 1000 };
      }
      if (cmd === "tray_status") return { created: false };
      return null;
    });
    await renderAppAt("/widgets");
    const nav = await screen.findByRole("navigation", { name: "Primary" });
    expect(nav.querySelector('a[href="/widgets"]')).not.toBeNull();
    expect(await screen.findByRole("heading", { name: "Widgets" })).toBeInTheDocument();
  });
});
