import { act, render, screen } from "@testing-library/react";
import { emit } from "@tauri-apps/api/event";
import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { createMemoryRouter, RouterProvider } from "react-router";
import { beforeEach, describe, expect, it, vi } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { standaloneRoutes } from "../../../app/routes";
import type { WidgetFeedMessage, WidgetView } from "../lib/types";
import { EVENT_WIDGET_FEED } from "../lib/widgetsClient";

type ResourceSnapshot = generated.resources.ResourceSnapshot;

/**
 * Counts renders of the window chrome (drag handle, close button, eight
 * resize edges) so a test can prove a feed tick no longer reconciles it -
 * item 8-2's `WidgetFeedBody` split. The real component is still rendered,
 * so the rest of this file's assertions keep working.
 */
let frameRenders = 0;

vi.mock("./WidgetFrame", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./WidgetFrame")>();
  return {
    WidgetFrame: (props: Parameters<typeof actual.WidgetFrame>[0]) => {
      frameRenders += 1;
      return actual.WidgetFrame(props);
    },
  };
});

const WIDGET: WidgetView = {
  id: "w1",
  kind: "compact-horizontal",
  mode: "window",
  effectiveMode: "window",
  modeNote: null,
  open: true,
  geometry: { x: null, y: null, width: 320, height: 64 },
  settings: null,
};

function snapshot(overrides: Partial<ResourceSnapshot> = {}): ResourceSnapshot {
  return {
    ts_unix_ms: 1,
    cpu: { total_pct: 0, per_core_pct: [], frequency_mhz: null },
    // `total_bytes: 0` by default so "Memory" stays a dash unless a case overrides it.
    memory: {
      total_bytes: 0,
      used_bytes: 0,
      available_bytes: 0,
      swap_total_bytes: 0,
      swap_used_bytes: 0,
    },
    disks: [],
    interfaces: [],
    gpus: [],
    top_processes: [],
    system: { uptime_secs: 0, load_average: null },
    pressure: null,
    temperatures: [],
    capabilities: {
      cpu_frequency_available: false,
      disk_io_available: false,
      gpu_available: false,
      per_process_gpu_available: false,
      pressure_available: false,
      load_average_available: false,
      temperatures_available: false,
      smart_available: false,
      cpu_temps_requires: null,
      cpu_temps_action_url: null,
    },
    ...overrides,
  } as ResourceSnapshot;
}

function snapshotMessage(cpu: number): WidgetFeedMessage {
  return {
    kind: "snapshot",
    source: "agent",
    snapshot: snapshot({ cpu: { total_pct: cpu, per_core_pct: [], frequency_mhz: null } }),
  };
}

function mockHost(options: { widget?: WidgetView; latest?: WidgetFeedMessage | null } = {}) {
  const commands: string[] = [];
  mockIPC(
    (cmd) => {
      commands.push(cmd);
      if (cmd === "widget_get") {
        if (!options.widget) throw "unknown widget 'w1'";
        return options.widget;
      }
      if (cmd === "widgets_feed_latest") return options.latest ?? null;
      return null;
    },
    { shouldMockEvents: true },
  );
  return commands;
}

function renderHost(path = "/widget/w1") {
  const router = createMemoryRouter(standaloneRoutes, { initialEntries: [path] });
  return render(<RouterProvider router={router} />);
}

/** The tile's value text, found from its label - see `bodies/shared/Tile.tsx`'s markup. */
function tileValue(label: string): string | null | undefined {
  return screen.getByText(label).closest(".au-widget-tile")?.querySelector(".au-widget-tile__value")
    ?.textContent;
}

describe("WidgetHost", () => {
  beforeEach(() => {
    mockWindows("widget-w1");
  });

  it("renders the widget body from the latest broadcast, then live updates", async () => {
    mockHost({ widget: WIDGET, latest: snapshotMessage(12) });
    renderHost();
    expect(await screen.findByText("12%")).toBeInTheDocument();
    await act(() => emit(EVENT_WIDGET_FEED, snapshotMessage(55)));
    expect(await screen.findByText("55%")).toBeInTheDocument();
    // Unknown memory total stays a dash.
    expect(tileValue("Memory")).toBe("—");
  });

  it("shows dashes before any data and never opens its own pillar subscription", async () => {
    const commands = mockHost({ widget: WIDGET });
    renderHost();
    await screen.findByText("CPU");
    expect(tileValue("CPU")).toBe("—");
    expect(commands.filter((cmd) => cmd.startsWith("pillar_"))).toEqual([]);
  });

  it("keeps the last snapshot and shows the problem when the feed degrades", async () => {
    mockHost({ widget: WIDGET, latest: snapshotMessage(30) });
    renderHost();
    await screen.findByText("30%");
    await act(() => emit(EVENT_WIDGET_FEED, { kind: "degraded", reason: "Agent offline" }));
    expect(await screen.findByRole("status")).toHaveTextContent("Agent offline");
    expect(tileValue("CPU")).toBe("30%");
  });

  it("renders without the app shell", async () => {
    mockHost({ widget: WIDGET });
    renderHost();
    await screen.findByText("CPU");
    expect(screen.queryByRole("navigation", { name: "Primary" })).toBeNull();
    expect(screen.getByRole("button", { name: "Close widget" })).toBeInTheDocument();
  });

  it("re-renders only the body on a feed tick, not the window chrome", async () => {
    mockHost({ widget: WIDGET, latest: snapshotMessage(12) });
    renderHost();
    await screen.findByText("12%");
    const before = frameRenders;

    await act(() => emit(EVENT_WIDGET_FEED, snapshotMessage(55)));
    await screen.findByText("55%");
    await act(() => emit(EVENT_WIDGET_FEED, snapshotMessage(56)));
    await screen.findByText("56%");

    expect(frameRenders).toBe(before);
  });

  it("reports unknown widgets and unknown types", async () => {
    mockHost();
    renderHost();
    expect(await screen.findByText("unknown widget 'w1'")).toBeInTheDocument();
  });

  it("reports a widget type this build does not know", async () => {
    mockHost({ widget: { ...WIDGET, kind: "from-the-future" } });
    renderHost();
    expect(await screen.findByText('Unknown widget type "from-the-future"')).toBeInTheDocument();
  });
});
