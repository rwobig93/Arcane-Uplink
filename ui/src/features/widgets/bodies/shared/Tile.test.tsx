import { render } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { ThemeProvider } from "../../../../design";
import { themes } from "../../../../design/tokens/themes";
import type { generated } from "../../../../app/ipc/pillars";
import {
  diskBusyTileId,
  diskTileId,
  FULL_DEFAULT_TILE_IDS,
  tileGroupChartColor,
  type TileValue,
} from "../../lib/tiles";
import type { WidgetFeedState, WidgetView } from "../../lib/types";
import { Tile } from "./Tile";
import { TileStrip } from "./TileStrip";
import tilesCss from "./tiles.css?raw";

type ResourceSnapshot = generated.resources.ResourceSnapshot;

/** A snapshot with several drives - the realistic case that pushes a full-strip widget's tile
 * count past what its original width assumed (see 17-7's brief on 14-15). */
function snapshotWithDrives(): ResourceSnapshot {
  const disk = (name: string) => ({
    name,
    mount_point: `${name}\\`,
    total_bytes: 100,
    used_bytes: 10,
    read_bps: null,
    write_bps: null,
    smart: null,
    busy_pct: 5,
  });
  return {
    ts_unix_ms: 1,
    cpu: { total_pct: 10, per_core_pct: [], frequency_mhz: null },
    memory: {
      total_bytes: 0,
      used_bytes: 0,
      available_bytes: 0,
      swap_total_bytes: 0,
      swap_used_bytes: 0,
    },
    disks: ["C:", "D:", "E:", "F:"].map(disk),
    interfaces: [],
    gpus: [
      {
        index: 0,
        name: "Test GPU",
        util_pct: 10,
        memory_used_bytes: 1,
        memory_total_bytes: 10,
        temperature_c: 50,
      },
    ],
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
  } as ResourceSnapshot;
}

/**
 * jsdom has no `ResizeObserver` - stubbed the same way as the design system's other uPlot-backed
 * tests (see `TimelineChart.test.tsx`).
 */
class FakeResizeObserver {
  observe(): void {}
  unobserve(): void {}
  disconnect(): void {}
}

vi.stubGlobal("ResizeObserver", FakeResizeObserver);

/**
 * Counts real `uPlot` construction so a test can prove a data-only update reuses the existing
 * chart instance instead of tearing it down and rebuilding it (see `TimeSeries.tsx`'s
 * `series`-keyed effect). jsdom has no real `<canvas>` 2D context, so this stub stands in for
 * uPlot the same way `TimelineChart.test.tsx` does.
 */
let constructCount = 0;
let setDataCount = 0;
type CapturedUPlotOpts = {
  series: Array<{ stroke?: string }>;
  scales?: Record<string, { range?: [number, number] }>;
};
let lastOpts: CapturedUPlotOpts | null = null;

vi.mock("uplot", () => {
  class MockUPlot {
    static paths = { bars: () => () => {} };
    static pxRatio = 1;
    constructor(opts: CapturedUPlotOpts) {
      constructCount += 1;
      lastOpts = opts;
    }
    setData(): void {
      setDataCount += 1;
    }
    setSize(): void {}
    destroy(): void {}
  }
  return { default: MockUPlot };
});

/** A function call's return type is never narrowed by the caller, unlike a bare variable read -
 * avoids TS incorrectly treating `lastOpts` as permanently `null` after the reset below. */
function currentOpts(): CapturedUPlotOpts | null {
  return lastOpts;
}

function tile(overrides: Partial<TileValue> = {}): TileValue {
  return {
    id: "cpu-load",
    group: "cpu",
    label: "CPU",
    value: "10%",
    raw: 10,
    isPercent: true,
    ...overrides,
  };
}

describe("Tile", () => {
  it("does not recreate the uPlot chart when only the sparkline data updates", () => {
    constructCount = 0;
    // The sparkline buffer needs >= 2 points before `TimeSeries` leaves its empty state and
    // mounts a chart, so the first uPlot construction happens on the second tick.
    const { rerender } = render(
      <ThemeProvider>
        <Tile tile={tile({ raw: 10 })} ts={1_000} size="full" />
      </ThemeProvider>,
    );
    expect(constructCount).toBe(0);

    rerender(
      <ThemeProvider>
        <Tile tile={tile({ raw: 20 })} ts={2_000} size="full" />
      </ThemeProvider>,
    );
    expect(constructCount).toBe(1);

    // A later feed tick: a brand-new `TileValue` object (as `buildTiles` produces every time)
    // with the same label/group but a different reading and timestamp - only the chart's
    // `data` should change.
    rerender(
      <ThemeProvider>
        <Tile tile={tile({ raw: 30 })} ts={3_000} size="full" />
      </ThemeProvider>,
    );

    expect(constructCount).toBe(1);
  });

  it("does not redraw the chart when a render brings no new reading", () => {
    const { rerender } = render(
      <ThemeProvider>
        <Tile tile={tile({ raw: 10 })} ts={1_000} size="full" />
      </ThemeProvider>,
    );
    rerender(
      <ThemeProvider>
        <Tile tile={tile({ raw: 20 })} ts={2_000} size="full" />
      </ThemeProvider>,
    );
    setDataCount = 0;

    // Same snapshot timestamp and reading, re-rendered for some other reason
    // (a config push, the problem banner appearing): the sparkline window has
    // not moved, so uPlot must not be handed new data - item 8-2.
    rerender(
      <ThemeProvider>
        <Tile tile={tile({ raw: 20 })} ts={2_000} size="full" />
      </ThemeProvider>,
    );
    expect(setDataCount).toBe(0);

    rerender(
      <ThemeProvider>
        <Tile tile={tile({ raw: 30 })} ts={3_000} size="full" />
      </ThemeProvider>,
    );
    expect(setDataCount).toBe(1);
  });

  it("keeps the value outside the chart element so the two can never overlap", () => {
    const { container } = render(
      <ThemeProvider>
        <Tile tile={tile()} ts={1_000} size="full" />
      </ThemeProvider>,
    );
    const chart = container.querySelector(".au-widget-tile__chart");
    const value = container.querySelector(".au-widget-tile__value");
    expect(chart).not.toBeNull();
    expect(value).not.toBeNull();
    expect(chart?.contains(value)).toBe(false);
  });

  it("pins the sparkline's y range to 0-100 for a percentage tile, and leaves it unset otherwise", () => {
    lastOpts = null;
    const { rerender } = render(
      <ThemeProvider>
        <Tile
          tile={tile({ id: "cpu-load", value: "10%", raw: 10, isPercent: true })}
          ts={1_000}
          size="full"
        />
      </ThemeProvider>,
    );
    // The chart only mounts once the sparkline has >= 2 points - see the first test above.
    rerender(
      <ThemeProvider>
        <Tile
          tile={tile({ id: "cpu-load", value: "20%", raw: 20, isPercent: true })}
          ts={2_000}
          size="full"
        />
      </ThemeProvider>,
    );
    expect(currentOpts()?.scales?.y?.range).toEqual([0, 100]);

    lastOpts = null;
    const { rerender: rerenderTemp } = render(
      <ThemeProvider>
        <Tile
          tile={tile({
            id: "cpu-temp",
            label: "CPU Temp",
            value: "40°C",
            raw: 40,
            isPercent: false,
          })}
          ts={1_000}
          size="full"
        />
      </ThemeProvider>,
    );
    rerenderTemp(
      <ThemeProvider>
        <Tile
          tile={tile({
            id: "cpu-temp",
            label: "CPU Temp",
            value: "45°C",
            raw: 45,
            isPercent: false,
          })}
          ts={2_000}
          size="full"
        />
      </ThemeProvider>,
    );
    // A non-percentage tile (temperature here) must keep uPlot's own auto-scale - a hard 0-100
    // range would wreck a series whose real values never reach that range.
    expect(currentOpts()?.scales?.y).toBeUndefined();
  });

  // 20-8: memory/GPU VRAM tiles are percent-shaped (`isPercentTileId` -> `raw` is 0-100) but
  // `tiles.ts` formats their `value` as a "used / total GiB" pair, which never ends in `%`. This
  // proves `Tile` decides off `tile.isPercent`, not a `%` suffix sniffed from `value` - it fails if
  // `percentYRange` reverts to the old `tile.value.endsWith("%")` check.
  it("pins the sparkline's y range to 0-100 for a percent-shaped tile whose value has no % suffix (memory/VRAM)", () => {
    lastOpts = null;
    const { rerender } = render(
      <ThemeProvider>
        <Tile
          tile={tile({
            id: "memory",
            label: "Memory",
            value: "3.5 / 16.0 GiB",
            raw: 21.875,
            isPercent: true,
          })}
          ts={1_000}
          size="full"
        />
      </ThemeProvider>,
    );
    rerender(
      <ThemeProvider>
        <Tile
          tile={tile({
            id: "memory",
            label: "Memory",
            value: "4.0 / 16.0 GiB",
            raw: 25,
            isPercent: true,
          })}
          ts={2_000}
          size="full"
        />
      </ThemeProvider>,
    );
    expect(currentOpts()?.scales?.y?.range).toEqual([0, 100]);
  });

  describe("chartScale (14-15)", () => {
    /** Mounts a percent or non-percent tile at the given `chartScale` and returns the y range
     * uPlot was actually constructed with (`undefined` = auto-scale) - the chart only mounts once
     * the sparkline has >= 2 points, so this always renders twice, as the tests above do. */
    function rangeFor(
      shape: "percent" | "non-percent",
      chartScale: "dynamic" | "absolute" | undefined,
    ): [number, number] | undefined {
      lastOpts = null;
      const props =
        shape === "percent"
          ? { id: "cpu-load", value: "10%", raw: 10, isPercent: true }
          : { id: "cpu-temp", label: "CPU Temp", value: "40°C", raw: 40, isPercent: false };
      const { rerender } = render(
        <ThemeProvider>
          <Tile tile={tile(props)} ts={1_000} size="full" chartScale={chartScale} />
        </ThemeProvider>,
      );
      const nextProps =
        shape === "percent"
          ? { id: "cpu-load", value: "20%", raw: 20, isPercent: true }
          : { id: "cpu-temp", label: "CPU Temp", value: "45°C", raw: 45, isPercent: false };
      rerender(
        <ThemeProvider>
          <Tile tile={tile(nextProps)} ts={2_000} size="full" chartScale={chartScale} />
        </ThemeProvider>,
      );
      return currentOpts()?.scales?.y?.range;
    }

    // Truth table across {percent-shaped, non-percent-shaped} x {undefined, "dynamic", "absolute"}
    // (plan step 8/9): "absolute" (or unset) pins a percent tile to [0, 100] - today's only
    // behaviour, and the default-equivalent (Decision 3/Step 5's correction: "dynamic" is the new
    // opt-in that removes the pin, not the no-op a naive reading of the two names would suggest).
    // Non-percent tiles never pin, regardless of `chartScale` - no defined ceiling exists for them.
    it.each([
      ["percent", undefined, [0, 100]],
      ["percent", "absolute", [0, 100]],
      ["percent", "dynamic", undefined],
      ["non-percent", undefined, undefined],
      ["non-percent", "absolute", undefined],
      ["non-percent", "dynamic", undefined],
    ] as const)("%s tile, chartScale=%s -> range %j", (shape, chartScale, expected) => {
      expect(rangeFor(shape, chartScale)).toEqual(expected);
    });
  });

  it.each(Object.keys(themes) as Array<keyof typeof themes>)(
    "gives the chart a resolved theme colour, not the border's CSS var, in the %s theme",
    (themeId) => {
      lastOpts = null;
      const { rerender } = render(
        <ThemeProvider themeId={themeId}>
          <Tile tile={tile({ raw: 10 })} ts={1_000} size="full" />
        </ThemeProvider>,
      );
      // The chart only mounts once the sparkline has >= 2 points - see the first test above.
      rerender(
        <ThemeProvider themeId={themeId}>
          <Tile tile={tile({ raw: 20 })} ts={2_000} size="full" />
        </ThemeProvider>,
      );

      const stroke = currentOpts()?.series[1]?.stroke;
      // `CanvasRenderingContext2D`/uPlot's `stroke` never resolves `var(...)` - passing one
      // through silently draws in black, which was the user-reported bug.
      expect(stroke).not.toMatch(/^var\(/);
      expect(stroke).toBe(tileGroupChartColor("cpu", themes[themeId]));
    },
  );
});

/** Extracts the body of a top-level `@` rule (e.g. `@container name (...)  { ... }`) by counting
 * braces from its opening `{` to the matching `}` - a naive `[^}]*` regex stops at the first
 * nested rule's closing brace instead of the block's own, since the block contains nested
 * selectors with their own `{}` pairs. */
function extractAtRuleBody(css: string, atRulePrelude: string): string {
  const start = css.indexOf(atRulePrelude);
  if (start === -1) throw new Error(`"${atRulePrelude}" not found in stylesheet`);
  const openBrace = css.indexOf("{", start);
  let depth = 0;
  for (let i = openBrace; i < css.length; i += 1) {
    if (css[i] === "{") depth += 1;
    else if (css[i] === "}") {
      depth -= 1;
      if (depth === 0) return css.slice(openBrace + 1, i);
    }
  }
  throw new Error(`unbalanced braces after "${atRulePrelude}"`);
}

describe("Tile height-responsive layout", () => {
  // jsdom does not implement `@container` (size) evaluation - see
  // https://github.com/jsdom/jsdom/issues/3410 - so there is no way to render at a given
  // container height in this test environment and assert the computed layout. These tests
  // instead assert the two things jsdom *can* prove: that `.au-widget-tile` is wired up as a
  // size query container at all, and that the specific stylesheet rule that would move the
  // chart next to the measurement is present with the geometry the plan calls for (chart on the
  // right, title above the measurement on the left). The actual visual switch at real window
  // heights (full strip, compact horizontal, compact vertical, both tile sizes, dragged down to
  // the minimum height) was checked manually - see the completion report.

  it("wires .au-widget-tile up as a size query container", () => {
    const rule = tilesCss.match(/\.au-widget-tile\s*\{[^}]*\}/);
    expect(rule).not.toBeNull();
    expect(rule?.[0]).toMatch(/container-type:\s*size/);
    expect(rule?.[0]).toMatch(/container-name:\s*au-tile/);
  });

  it("moves the chart to the right of the label/value column below the height threshold", () => {
    const body = extractAtRuleBody(tilesCss, "@container au-tile");

    // Threshold: the exact measured natural (no-clip) stacked height of a `--full` tile - see
    // the comment above this rule in tiles.css for how that number (68px) was measured.
    expect(tilesCss).toMatch(/@container au-tile \(max-height: 68px\)/);

    // `.au-widget-tile__label`/`__value`/`__chart` each appear twice in this block: once in the
    // combined `position: absolute` selector list, once in their own rule with the actual inset
    // geometry - pick the one that carries a `:` declaration beyond `position` so both halves of
    // the switch are genuinely exercised.
    function standaloneRule(className: string): string {
      const matches = [...body.matchAll(new RegExp(`\\.${className}\\s*\\{([^}]*)\\}`, "g"))];
      const geometryMatch = matches.find((m) => /top|right|bottom|left/.test(m[1]));
      return geometryMatch?.[0] ?? "";
    }

    const labelRule = standaloneRule("au-widget-tile__label");
    const valueRule = standaloneRule("au-widget-tile__value");
    const chartRule = standaloneRule("au-widget-tile__chart");

    // Label and value stay in a left column (constrained by a `right` inset); the chart is
    // pushed past that same boundary via a matching `left` inset - i.e. the chart genuinely sits
    // to the right of the measurement, not just "somewhere else".
    expect(labelRule).toMatch(/right:\s*calc\(50% \+ 2px\)/);
    expect(valueRule).toMatch(/right:\s*calc\(50% \+ 2px\)/);
    expect(chartRule).toMatch(/left:\s*calc\(50% \+ 2px\)/);

    // Title (label) stays above the measurement (value): `top: 0` vs `bottom: 0`.
    expect(labelRule).toMatch(/top:\s*0/);
    expect(valueRule).toMatch(/bottom:\s*0/);

    // All three are pulled out of normal flow into that arrangement.
    expect(body).toMatch(
      /\.au-widget-tile__label,\s*\.au-widget-tile__value,\s*\.au-widget-tile__chart\s*\{\s*position:\s*absolute;/,
    );
  });

  it("renders title, value and chart as siblings in one DOM tree - the CSS switch never adds or removes any of them", () => {
    const { container } = render(
      <ThemeProvider>
        <Tile tile={tile({ raw: 10 })} ts={1_000} size="full" />
      </ThemeProvider>,
    );
    expect(container.querySelector(".au-widget-tile__label")).not.toBeNull();
    expect(container.querySelector(".au-widget-tile__chart")).not.toBeNull();
    expect(container.querySelector(".au-widget-tile__value")).not.toBeNull();
  });
});

describe("Tile width legibility (17-7 Decision 1)", () => {
  // jsdom does not lay out flex/overflow, so - as with the height-responsive block above - these
  // assert what jsdom *can* prove: the stylesheet rules a realistic tile count actually depends on
  // for legibility. The real visual result (a full-strip widget with 12+ tiles at the default
  // window size, and an old narrow window scrolling instead of clipping) was checked manually -
  // see the completion report.

  it("raises the full/compact tile floor widths past the old 72px/52px", () => {
    const fullRule = tilesCss.match(/\.au-widget-tile--full\s*\{[^}]*\}/)?.[0] ?? "";
    const compactRule = tilesCss.match(/\.au-widget-tile--compact\s*\{[^}]*\}/)?.[0] ?? "";
    const fullMinWidth = Number(fullRule.match(/min-width:\s*(\d+)px/)?.[1]);
    const compactMinWidth = Number(compactRule.match(/min-width:\s*(\d+)px/)?.[1]);
    expect(fullMinWidth).toBeGreaterThan(72);
    expect(compactMinWidth).toBeGreaterThan(52);
    // Must match `bodies/full/index.ts`/`bodies/compact-horizontal/index.ts`'s own
    // `TILE_MIN_WIDTH`, or `minWidthForTileCount` silently under/over-sizes the window.
    expect(fullMinWidth).toBe(88);
    expect(compactMinWidth).toBe(64);
  });

  it("scrolls a tile row horizontally instead of clipping tiles once they no longer fit", () => {
    const rowRule = tilesCss.match(/\.au-widget-tiles--row\s*\{[^}]*\}/)?.[0] ?? "";
    expect(rowRule).toMatch(/overflow-x:\s*auto/);
    // A wrapped row would need MORE height, which a fixed-height widget window doesn't have -
    // scrolling, not wrapping, is what makes every tile reachable without more vertical space.
    expect(rowRule).toMatch(/flex-wrap:\s*nowrap/);
  });

  it("keeps every configured tile in the DOM at a realistic (14-tile) count - scrolling, not dropping, is what makes them reachable", () => {
    const manyTileIds = [
      ...FULL_DEFAULT_TILE_IDS,
      diskBusyTileId("C:"),
      diskBusyTileId("D:"),
      diskTileId("C:"),
      diskTileId("D:"),
      diskBusyTileId("E:"),
      diskBusyTileId("F:"),
    ];
    const feed: WidgetFeedState = {
      snapshot: snapshotWithDrives(),
      source: "agent",
      problem: null,
      seed: null,
    };
    const widget: WidgetView = {
      id: "a",
      kind: "full",
      mode: "window",
      effectiveMode: "window",
      modeNote: null,
      open: true,
      geometry: { x: null, y: null, width: 780, height: 110 },
      settings: { tiles: manyTileIds },
    };
    const { container } = render(
      <ThemeProvider>
        <TileStrip
          widget={widget}
          feed={feed}
          defaultTileIds={FULL_DEFAULT_TILE_IDS}
          includeDisks
          direction="row"
          tileSize="full"
        />
      </ThemeProvider>,
    );
    expect(container.querySelectorAll(".au-widget-tile")).toHaveLength(manyTileIds.length);
  });
});
