import "uplot/dist/uPlot.min.css";
import uPlot from "uplot";
import { useEffect, useRef } from "react";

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
  height?: number;
  showLegend?: boolean;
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
  showAxes = false,
  yRange,
  empty,
  emptyMessage = "No data",
}: TimeSeriesProps) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const uplotRef = useRef<uPlot | null>(null);
  const { theme } = useTheme();
  const chartHeight = height ?? DEFAULT_HEIGHT;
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

    const palette = paletteFromTheme(theme);
    const fallback = DEFAULT_PALETTE_KEYS.map((k) => palette[k]);

    const opts: uPlot.Options = {
      width: host.clientWidth || 300,
      height: chartHeight,
      pxAlign: false,
      cursor: { show: !showLegend ? false : true },
      legend: { show: showLegend },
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
    };

    const u = new uPlot(opts, data, host);
    uplotRef.current = u;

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
  }, [theme.id, seriesKey, height, chartHeight, showLegend, showAxes, yRangeKey, empty]);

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

  return <div className="au-time-series" ref={hostRef} style={{ height: chartHeight }} />;
}
