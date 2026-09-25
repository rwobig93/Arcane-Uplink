import "uplot/dist/uPlot.min.css";
import uPlot from "uplot";
import { useEffect, useRef, useState } from "react";

import { useTheme } from "../../theme/ThemeContext";
import "./timeSeries.css";

export interface TimeSeriesSeries {
  label: string;
  color?: string;
}

export interface TimeSeriesProps {
  /** uPlot-aligned data: `[xValues, ...yValuesPerSeries]`. */
  data: uPlot.AlignedData;
  series: TimeSeriesSeries[];
  /** Chart plot-area height in pixels. This is the uPlot canvas's own height only - when
   * `showLegend` is on, the React legend footer described below renders BELOW it and adds its own
   * (unreserved-in-advance, natural-flow) height on top, so the component's total rendered height
   * is `height` plus the footer's rendered height, not `height` alone. Callers that already size a
   * surrounding layout around this component's total height need to account for that when turning
   * `showLegend` on. */
  height?: number;
  /** Renders a React-owned legend footer below the chart (series colour swatch + label, plus the
   * hovered value when the cursor is over a data point) instead of uPlot's native legend. uPlot's
   * built-in legend renders as a `<table>` in normal flow inside this component's fixed-height
   * chart host with no reserved space, so it visually overflows onto whatever sits below the chart
   * in the caller's layout - `legend: { show: false }` is always set on the underlying uPlot
   * instance now, so that native legend is never rendered, regardless of this prop. */
  showLegend?: boolean;
  /** Shows uPlot's hover crosshair/cursor. Independent of `showLegend` - a caller can get a hover
   * cursor without a legend, or a legend without a hover cursor. Defaults to `true`: a hover
   * cursor is cheap and broadly useful, so callers that only want to suppress it opt out
   * explicitly rather than every caller opting in. */
  showCursor?: boolean;
  showAxes?: boolean;
  /** Pins the y scale to a fixed `[min, max]` instead of uPlot's default auto-scale-to-visible-
   * window behaviour. Opt-in per caller - a percentage series (already 0-100) reads as a steep
   * climb when a real 47.8% to 48.3% drift is stretched across the full chart height on every
   * redraw, even though the value barely moved; a fixed range makes small drift read as flat.
   * Omitted by default so non-percentage series (bytes/sec, temperatures) keep auto-scaling. */
  yRange?: [number, number];
  /** When true, renders an empty-state message instead of a chart (e.g. no data yet). */
  empty?: boolean;
  emptyMessage?: string;
  /** Overrides how a hovered/current value is rendered in the legend footer (see
   * `formatSeriesValue` below). Purely additive - `null`/`NaN` values still render as `-` before
   * this is ever called, so a caller only ever sees genuine numbers, and omitting the prop keeps
   * the historical `toFixed(2)`-style formatting byte-for-byte (item 17-10). This stays generic on
   * purpose: `TimeSeries` is shared with network, reachability and installs, so no caller-specific
   * unit knowledge (e.g. bytes) belongs here - a feature that needs that passes its own formatter. */
  formatValue?: (value: number) => string;
}

const DEFAULT_PALETTE_KEYS: Array<keyof ReturnType<typeof paletteFromTheme>> = [
  "accentPrimary",
  "accentSecondary",
  "success",
  "warning",
  "danger",
  "info",
];

function paletteFromTheme(theme: ReturnType<typeof useTheme>["theme"]) {
  return {
    accentPrimary: theme.colors.accent.primary,
    accentSecondary: theme.colors.accent.secondary,
    success: theme.colors.status.success,
    warning: theme.colors.status.warning,
    danger: theme.colors.status.danger,
    info: theme.colors.status.info,
  };
}

/** Formats a hovered/current series value for the legend footer. `null`/`NaN` (outside the
 * plotted range, or a genuinely missing sample) always render as a dash rather than "NaN" or a
 * blank cell - regardless of `formatValue`, so a caller-supplied formatter never has to guard
 * against those cases itself. When no `formatValue` is given, integers render bare and anything
 * else rounds to 2 decimals so a noisy float series doesn't spam a dozen digits into a small
 * footer row - this is the exact historical (pre-17-10) behaviour, pinned by `TimeSeries.test.tsx`
 * so adding `formatValue` stays a purely additive change for every existing caller. */
function formatSeriesValue(
  value: number | null | undefined,
  formatValue?: (value: number) => string,
): string {
  if (value == null || Number.isNaN(value)) return "-";
  if (formatValue) return formatValue(value);
  return Number.isInteger(value) ? String(value) : value.toFixed(2);
}

/**
 * Thin `uPlot` wrapper pre-configured with the design system's token
 * colours/sizing. Retention/point-count decisions belong to the caller -
 * see `pointCountFromPixelWidth` for sizing a data source to the chart's
 * actual rendered width.
 */
const DEFAULT_HEIGHT = 160;

export function TimeSeries({
  data,
  series,
  height,
  showLegend = false,
  showCursor = true,
  showAxes = false,
  yRange,
  empty,
  emptyMessage = "No data",
  formatValue,
}: TimeSeriesProps) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const uplotRef = useRef<uPlot | null>(null);
  const { theme } = useTheme();
  const chartHeight = height ?? DEFAULT_HEIGHT;
  const palette = paletteFromTheme(theme);
  const fallback = DEFAULT_PALETTE_KEYS.map((k) => palette[k]);
  const seriesColors = series.map((s, i) => s.color ?? fallback[i % fallback.length]);
  // uPlot HOVER index into `data`/`series` (its own `cursor.idx`/`legend.idx` convention), or
  // `null` when the pointer is outside the plot area - only ever set from `hooks.setLegend` below,
  // and only tracked while `showLegend` is on (see that effect's early-out) so callers that don't
  // render a legend don't pay for tracking hover state they never display.
  const [hoverIdx, setHoverIdx] = useState<number | null>(null);
  // uPlot's chart chrome is built from `series`/`yRange`, so a genuine change to either has to
  // rebuild the instance - but an array literal a parent recreates on every render is not a
  // change. Keying the build effect on structure instead of identity stops callers that pass a
  // fresh literal per render (the resources overview HUD's 1 Hz sparklines) from destroying and
  // recreating a chart - canvas, ResizeObserver and all - on every snapshot.
  const seriesKey = JSON.stringify(series.map((entry) => [entry.label, entry.color ?? null]));
  const yRangeKey = yRange ? `${yRange[0]}:${yRange[1]}` : "";

  useEffect(() => {
    const host = hostRef.current;
    if (!host || empty) return;

    const opts: uPlot.Options = {
      width: host.clientWidth || 300,
      height: chartHeight,
      pxAlign: false,
      cursor: { show: showCursor },
      // The caller-visible legend is a React footer below the chart host (rendered further down,
      // driven by the `setLegend` hook below), never uPlot's native legend - that native legend is
      // a single `<table>` that renders in normal flow INSIDE this fixed-height host with no
      // reserved space, so it overflows onto whatever the caller places below the chart. Always
      // off, regardless of `showLegend`, so that overflow can't happen by construction (see the
      // uPlot entry in `library-gotchas.md`).
      legend: { show: false },
      scales: yRange ? { x: { time: false }, y: { range: yRange } } : { x: { time: false } },
      // uPlot draws axes to canvas and never resolves `var(...)`, so a caller that turns axes on
      // needs the theme's concrete colour here or it silently falls back to uPlot's hardcoded
      // black default (see `tiles.ts`'s `tileGroupChartColor` for the same constraint on series
      // strokes).
      axes: [
        { show: showAxes, stroke: theme.colors.text.secondary },
        { show: showAxes, stroke: theme.colors.text.secondary },
      ],
      series: [
        {},
        ...series.map((s, i) => ({
          label: s.label,
          stroke: s.color ?? fallback[i % fallback.length],
          width: 1.5,
          points: { show: false },
        })),
      ],
      ...(showLegend
        ? {
            hooks: {
              // Fires only when uPlot's resolved data index actually changes (not on every
              // mousemove - see `updateCursor()`'s `shouldSetLegend` gating in `uPlot.esm.js`),
              // and that gating is independent of `legend.show`, so this stays cheap even with the
              // native legend permanently off above. `idx` is `null` whenever the pointer is
              // outside the plot area, never a fabricated index.
              setLegend: [
                (u: uPlot) => {
                  setHoverIdx(u.legend.idx ?? null);
                },
              ],
            },
          }
        : {}),
    };

    const u = new uPlot(opts, data, host);
    uplotRef.current = u;
    // A rebuild means a new x-domain/series set, so any previously hovered index no longer
    // necessarily names the same sample - drop it rather than risk showing a stale readout.
    setHoverIdx(null);

    // Callers that omit `height` render into a container that grows to fill
    // available space, so a transient near-zero measurement during layout
    // gets a sane floor. Callers with an explicit height below that floor
    // (e.g. widget tiles at 18/32px) are honoured exactly - forcing the
    // canvas taller than the space they asked for would draw past it and
    // overlap whatever sits below.
    const minHeight = height ?? 50;
    const ro = new ResizeObserver(() => {
      const rect = host.getBoundingClientRect();
      u.setSize({ width: Math.max(50, rect.width), height: Math.max(minHeight, rect.height) });
    });
    ro.observe(host);

    return () => {
      ro.disconnect();
      u.destroy();
      uplotRef.current = null;
    };
    // Series definitions (labels/colours/theme) determine chart chrome and
    // require a full rebuild; `data` updates are pushed via the effect below.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [
    theme.id,
    seriesKey,
    height,
    chartHeight,
    showLegend,
    showCursor,
    showAxes,
    yRangeKey,
    empty,
  ]);

  useEffect(() => {
    uplotRef.current?.setData(data);
  }, [data]);

  if (empty) {
    return (
      <div className="au-time-series au-time-series--empty" style={{ height: chartHeight }}>
        {emptyMessage}
      </div>
    );
  }

  // `hoverIdx` is only ever set from a real uPlot data index (see the `setLegend` hook above), but
  // guard against it outliving a `data` array that shrank out from under it (e.g. a range change
  // lands between the hook firing and this render) - fall back to the static legend rather than
  // reading a stale/out-of-bounds sample.
  const xLength = data[0]?.length ?? 0;
  const hovered = hoverIdx !== null && hoverIdx >= 0 && hoverIdx < xLength ? hoverIdx : null;

  return (
    <div className="au-time-series-root">
      <div className="au-time-series" ref={hostRef} style={{ height: chartHeight }} />

      {showLegend && (
        <ul className="au-time-series__footer" aria-label="Chart legend">
          {series.map((s, i) => (
            <li key={s.label} className="au-time-series__legend-item">
              <span
                className="au-time-series__legend-swatch"
                style={{ backgroundColor: seriesColors[i] }}
              />
              {hovered !== null
                ? `${s.label}: ${formatSeriesValue(data[i + 1]?.[hovered] as number | null | undefined, formatValue)}`
                : s.label}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
