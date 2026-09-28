import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { mockIPC } from "@tauri-apps/api/mocks";
import type { InvokeArgs } from "@tauri-apps/api/core";
import { describe, expect, it } from "vitest";

import { ThemeProvider } from "../../design";
import type { WidgetsOverview, WidgetView } from "./lib/types";
import WidgetsPage from "./index";

const WIDGET: WidgetView = {
  id: "w1",
  kind: "compact-horizontal",
  mode: "onDesktop",
  effectiveMode: "window",
  modeNote: "Not available yet",
  open: true,
  geometry: { x: 10, y: 10, width: 320, height: 64 },
  settings: null,
};

function overview(partial: Partial<WidgetsOverview> = {}): WidgetsOverview {
  return {
    keepOpenWhenMainClosed: true,
    hidden: false,
    widgets: [WIDGET],
    modes: [
      { mode: "window", available: true, reason: null, note: null },
      { mode: "alwaysOnTop", available: true, reason: null, note: null },
      { mode: "onDesktop", available: false, reason: "Not available yet", note: null },
    ],
    ...partial,
  };
}

function mockWidgets(state: WidgetsOverview) {
  const calls: Array<[string, InvokeArgs | undefined]> = [];
  mockIPC((cmd, args) => {
    calls.push([cmd, args]);
    if (cmd === "widgets_list") return state;
    if (cmd === "widgets_add") return { ...WIDGET, id: "w2", mode: "alwaysOnTop" };
    // `WidgetsPage` itself subscribes once (17-8) so the tile picker's OPTION list can discover
    // currently-plugged-in drives; it replays as a list of messages (`widgets_feed_latest`). The
    // preview values shown inside the picker no longer come from this feed at all.
    if (cmd === "widgets_feed_latest") return [];
    return null;
  });
  return calls;
}

function renderPage() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={client}>
      <ThemeProvider>
        <WidgetsPage />
      </ThemeProvider>
    </QueryClientProvider>,
  );
}

describe("WidgetsPage", () => {
  it("adds a widget of the chosen type and mode at the type's default size", async () => {
    const calls = mockWidgets(overview({ widgets: [] }));
    renderPage();
    const button = await screen.findByRole("button", { name: "Add widget" });
    await waitFor(() => expect(button).toBeEnabled());
    fireEvent.change(screen.getByLabelText("Mode"), { target: { value: "window" } });
    fireEvent.click(button);
    await waitFor(() => expect(calls.some(([cmd]) => cmd === "widgets_add")).toBe(true));
    const [, args] = calls.find(([cmd]) => cmd === "widgets_add")!;
    // 940, not 720: the full strip's `defaultSize` was raised to its
    // tile-count-derived `minSize` (9-9), then again to 940 by 17-7's wider
    // per-tile floor, so a new widget never starts below it. Height 48
    // (was 110, 20-7): the new floor sits a full tile's compact
    // side-by-side layout height below `tiles.css`'s 68px threshold, so a
    // brand-new full-strip widget starts in the slim layout already.
    expect(args).toMatchObject({ kind: "full", mode: "window", width: 940, height: 48 });
  });

  it("lists widgets with the fallback note and offers on-desktop only as unavailable", async () => {
    mockWidgets(overview());
    renderPage();
    const item = await screen.findByRole("listitem", { name: "Compact (horizontal) 1" });
    expect(within(item).getByText("Running as Window")).toBeInTheDocument();
    const option = within(item).getByRole("option", { name: "On desktop (unavailable)" });
    expect(option).toBeDisabled();
  });

  it("toggles keep-open, defaulting to on", async () => {
    const calls = mockWidgets(overview());
    renderPage();
    const toggle = await screen.findByLabelText("Keep widgets open when the main window is closed");
    await waitFor(() => expect(toggle).toBeEnabled());
    expect(toggle).toBeChecked();
    fireEvent.click(toggle);
    await waitFor(() =>
      expect(calls).toContainEqual(["widgets_set_keep_open", { enabled: false }]),
    );
  });

  it("removes and closes widgets through the Rust commands", async () => {
    const calls = mockWidgets(overview());
    renderPage();
    const item = await screen.findByRole("listitem", { name: "Compact (horizontal) 1" });
    fireEvent.click(within(item).getByRole("button", { name: "Close" }));
    await waitFor(() =>
      expect(calls).toContainEqual(["widgets_set_open", { id: "w1", open: false }]),
    );
    await waitFor(() => expect(within(item).getByRole("button", { name: "Remove" })).toBeEnabled());
    fireEvent.click(within(item).getByRole("button", { name: "Remove" }));
    await waitFor(() => expect(calls).toContainEqual(["widgets_remove", { id: "w1" }]));
  });

  it("shows the estimated budget for open widgets", async () => {
    mockWidgets(overview());
    renderPage();
    expect(
      await screen.findByText("1 open widget: estimated up to 80 MB memory and 1% of one CPU core"),
    ).toBeInTheDocument();
  });

  it("surfaces command errors", async () => {
    mockIPC((cmd) => {
      if (cmd === "widgets_list") return overview();
      if (cmd === "widgets_set_keep_open") throw "window 'widget-x' may not manage widgets";
      if (cmd === "widgets_feed_latest") return [];
      return null;
    });
    renderPage();
    const toggle = await screen.findByLabelText("Keep widgets open when the main window is closed");
    await waitFor(() => expect(toggle).toBeEnabled());
    fireEvent.click(toggle);
    expect(await screen.findByRole("alert")).toHaveTextContent("may not manage widgets");
  });
});
