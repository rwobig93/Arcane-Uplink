import { act, render, screen } from "@testing-library/react";
import { emit } from "@tauri-apps/api/event";
import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { createMemoryRouter, RouterProvider } from "react-router";
import { beforeEach, describe, expect, it, vi } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { standaloneRoutes } from "../../../app/routes";
import { minWidthForTileCount } from "../bodies/full";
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

/**
 * jsdom has no `ResizeObserver` and no real `<canvas>` 2D context, so a tile whose sparkline has
 * enough points to draw needs both stubbed - same approach as `bodies/shared/Tile.test.tsx`.
 */
class FakeResizeObserver {
  observe(): void {}
  unobserve(): void {}
  disconnect(): void {}
}

vi.stubGlobal("ResizeObserver", FakeResizeObserver);

vi.mock("uplot", () => {
  class MockUPlot {
    static paths = { bars: () => () => {} };
    static pxRatio = 1;
    setData(): void {}
    setSize(): void {}
    destroy(): void {}
  }
  return { default: MockUPlot };
});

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

function snapshotMessage(cpu: number, ts = 1): WidgetFeedMessage {
  return {
    kind: "snapshot",
    source: "agent",
    snapshot: snapshot({
      ts_unix_ms: ts,
      cpu: { total_pct: cpu, per_core_pct: [], frequency_mhz: null },
    }),
  };
}

function mockHost(options: { widget?: WidgetView; replay?: WidgetFeedMessage[] } = {}) {
  const commands: string[] = [];
  mockIPC(
    (cmd) => {
      commands.push(cmd);
      if (cmd === "widget_get") {
        if (!options.widget) throw "unknown widget 'w1'";
        return options.widget;
      }
      if (cmd === "widgets_feed_latest") return options.replay ?? [];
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

/** The tile's chart; `au-time-series--empty` means it has too few readings to draw a line. */
function tileChart(label: string): Element | null | undefined {
  return screen.getByText(label).closest(".au-widget-tile")?.querySelector(".au-time-series");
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
    mockHost({ widget: WIDGET, replay: [snapshotMessage(12)] });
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
    mockHost({ widget: WIDGET, replay: [snapshotMessage(30)] });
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
    mockHost({ widget: WIDGET, replay: [snapshotMessage(12)] });
    renderHost();
    await screen.findByText("12%");
    const before = frameRenders;

    await act(() => emit(EVENT_WIDGET_FEED, snapshotMessage(55)));
    await screen.findByText("55%");
    await act(() => emit(EVENT_WIDGET_FEED, snapshotMessage(56)));
    await screen.findByText("56%");

    expect(frameRenders).toBe(before);
  });

  it("draws the seeded history a widget opened into, without asking the agent for it", async () => {
    const ts = 600_000;
    // What the host replays to a window that opened mid-broadcast: the
    // five-minute history seed and the last snapshot (`widgets_feed_latest`).
    const commands = mockHost({
      widget: WIDGET,
      replay: [
        {
          kind: "seed",
          series: [
            {
              key: { metric: "CpuTotalPct", instance: null },
              ts: [ts - 2_000, ts - 1_000],
              values: [40, 41],
            },
          ],
        },
        snapshotMessage(42, ts),
      ],
    });
    renderHost();
    expect(await screen.findByText("42%")).toBeInTheDocument();
    // Seeded readings plus the live one: the line is there on the first frame
    // instead of appearing minutes later.
    expect(tileChart("CPU")).not.toHaveClass("au-time-series--empty");
    // Memory has no seeded series and one live reading, so it stays a gap.
    expect(tileChart("Memory")).toHaveClass("au-time-series--empty");
    expect(commands.filter((cmd) => cmd.startsWith("pillar_"))).toEqual([]);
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

  describe("live minimum size (item 14-18)", () => {
    /** Records every IPC call (command and raw args) the window chrome makes. */
    function mockLiveMinSizeHost(options: {
      settings: unknown;
      outerSize: { width: number; height: number };
    }) {
      const calls: Array<{ cmd: string; args: unknown }> = [];
      mockIPC(
        (cmd, args) => {
          calls.push({ cmd, args });
          if (cmd === "widget_get") {
            return { ...WIDGET, kind: "full", settings: options.settings };
          }
          if (cmd === "widgets_feed_latest") return [];
          if (cmd === "plugin:window|scale_factor") return 1;
          if (cmd === "plugin:window|outer_size") return options.outerSize;
          return null;
        },
        { shouldMockEvents: true },
      );
      return calls;
    }

    function setMinSizeWidth(calls: Array<{ cmd: string; args: unknown }>): number | undefined {
      const call = calls.find((c) => c.cmd === "plugin:window|set_min_size");
      const args = call?.args as { value: { size: { width: number } } } | undefined;
      return args?.value.size.width;
    }

    it("pushes a recomputed minimum once the widget's settings need more than the static floor", async () => {
      const tiles = Array.from({ length: 12 }, (_, i) => `tile-${i}`);
      const calls = mockLiveMinSizeHost({
        settings: { tiles },
        outerSize: { width: 320, height: 64 },
      });
      renderHost();

      await vi.waitFor(() => expect(setMinSizeWidth(calls)).toBe(minWidthForTileCount(12)));
      // The mocked current width (320) is below the new floor - nudged up
      // via `set_size` too, since `set_min_size` alone never grows an
      // already-open window.
      await vi.waitFor(() =>
        expect(calls.some((c) => c.cmd === "plugin:window|set_size")).toBe(true),
      );
    });

    it("never pushes a minimum smaller than the type's own static floor", async () => {
      // Untouched default settings: `resolveTileIds` falls back to
      // `FULL_DEFAULT_TILE_IDS` (8 tiles, no snapshot to add drives from),
      // which recomputes smaller than the static 940px `minSize` (17-7's
      // wider per-tile floor) - the static floor must win.
      const calls = mockLiveMinSizeHost({
        settings: { tiles: null },
        outerSize: { width: 940, height: 110 },
      });
      renderHost();

      await vi.waitFor(() => expect(setMinSizeWidth(calls)).toBe(940));
    });
  });
});
