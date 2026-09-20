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
  empty,
  emptyMessage = "No data",
}: TimeSeriesProps) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const uplotRef = useRef<uPlot | null>(null);
  const { theme } = useTheme();
  const chartHeight = height ?? DEFAULT_HEIGHT;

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
      scales: { x: { time: false } },
      axes: [{ show: showAxes }, { show: showAxes }],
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
  }, [theme.id, series, height, chartHeight, showLegend, showAxes, empty]);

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
