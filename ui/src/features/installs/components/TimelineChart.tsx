import "uplot/dist/uPlot.min.css";
import uPlot from "uplot";
import { useEffect, useMemo, useRef, useState } from "react";

import { useTheme } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import type { BucketSize, InstallBucket } from "../lib/buckets";
import "./timelineChart.css";

type ReliabilityEvent = generated.installs.ReliabilityEvent;

export interface TimeRangeSelection {
  start_unix_ms: number;
  end_unix_ms: number;
}

export interface TimelineChartProps {
  buckets: InstallBucket[];
  bucketSize: BucketSize;
  /** Reliability/crash events to draw as markers - only ever non-empty when the overlay is on (caller gates the query, mirroring `Timeline`'s `showReliability`). */
  reliabilityEvents: ReliabilityEvent[];
  /** Combined `InstallsCapabilities.reliability_available && <toggle>` flag, same convention as `Timeline.showReliability`. */
  showReliability: boolean;
  onSelectionChange: (selection: TimeRangeSelection | null) => void;
  height?: number;
}

interface SeriesDef {
  key: keyof Pick<InstallBucket, "installed" | "updated" | "uninstalled" | "failed">;
  label: string;
  colorKey: keyof ReturnType<typeof paletteFromTheme>;
}

const SERIES_DEFS: SeriesDef[] = [
  { key: "installed", label: "Installed", colorKey: "success" },
  { key: "updated", label: "Updated", colorKey: "info" },
  { key: "uninstalled", label: "Uninstalled", colorKey: "warning" },
  { key: "failed", label: "Failed", colorKey: "danger" },
];

function paletteFromTheme(theme: ReturnType<typeof useTheme>["theme"]) {
  return {
    success: theme.colors.status.success,
    info: theme.colors.status.info,
    warning: theme.colors.status.warning,
    danger: theme.colors.status.danger,
    marker: theme.colors.accent.primary,
  };
}

/**
 * Cumulative-sum stacking for uPlot bars - mirrors the `series[0]==seriesIdx`
 * / `dataY0 = u.data[band.series[1]]` contract used by `uPlot.paths.bars`
 * internally (see uPlot's own stacked-bars demo, `stack()` in
 * https://leeoniya.github.io/uPlot/demos/stack.js): each stacked series'
 * band points back at the previous cumulative series so bars are drawn from
 * the prior stack height instead of from zero.
 */
function stackBuckets(
  xValues: number[],
  rawSeries: number[][],
): { data: uPlot.AlignedData; bands: uPlot.Band[] } {
  const accum = new Array(xValues.length).fill(0);
  const stacked = rawSeries.map((series) => series.map((v, i) => (accum[i] += v)));
  const bands: uPlot.Band[] = [];
  for (let seriesIndex = 2; seriesIndex <= rawSeries.length; seriesIndex++) {
    bands.push({ series: [seriesIndex, seriesIndex - 1] });
  }
  return { data: [xValues, ...stacked] as uPlot.AlignedData, bands };
}

function formatSelectionBound(ms: number): string {
  return new Date(ms).toLocaleString(undefined, {
    month: "short",
    day: "numeric",
    hour: "numeric",
    minute: "2-digit",
  });
}

/**
 * Reliability marker row height above the tallest stacked bar, in canvas
 * pixels - drawn by a `draw` hook rather than as a uPlot series/point so
 * marker timestamps don't have to align to bucket boundaries (plan step 4).
 */
const MARKER_ROW_PX = 14;

/**
 * uPlot stacked-bar chart of installs/updates/uninstalls/failures per time
 * bucket (plan step 1-2), with drag-select brushing that reports a time
 * filter to the caller and a visible "Clear selection" control (plan step
 * 2), plus an optional reliability/crash marker overlay with its own empty
 * state (plan step 4).
 */
export function TimelineChart({
  buckets,
  bucketSize,
  reliabilityEvents,
  showReliability,
  onSelectionChange,
  height = 220,
}: TimelineChartProps) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const uplotRef = useRef<uPlot | null>(null);
  const { theme } = useTheme();
  const [selection, setSelection] = useState<TimeRangeSelection | null>(null);

  const onSelectionChangeRef = useRef(onSelectionChange);
  useEffect(() => {
    onSelectionChangeRef.current = onSelectionChange;
  }, [onSelectionChange]);

  const markersRef = useRef<{ show: boolean; events: ReliabilityEvent[] }>({
    show: showReliability,
    events: reliabilityEvents,
  });
  useEffect(() => {
    markersRef.current = { show: showReliability, events: reliabilityEvents };
  }, [showReliability, reliabilityEvents]);

  const xValues = useMemo(() => buckets.map((b) => b.start_unix_ms / 1000), [buckets]);
  const domainStart = xValues[0];
  const domainEnd = xValues[xValues.length - 1];

  useEffect(() => {
    onSelectionChangeRef.current(selection);
  }, [selection]);

  useEffect(() => {
    const host = hostRef.current;
    if (!host || buckets.length === 0) return;

    const palette = paletteFromTheme(theme);
    const barsBuilder = uPlot.paths.bars!({ size: [0.6, 100] });

    const drawMarkers = (u: uPlot) => {
      const { show, events } = markersRef.current;
      if (!show || events.length === 0) return;

      const ctx = u.ctx;
      const y = u.bbox.top + MARKER_ROW_PX;
      const r = 4 * uPlot.pxRatio;

      ctx.save();
      ctx.fillStyle = palette.marker;
      for (const event of events) {
        const x = u.valToPos(event.ts_unix_ms / 1000, "x", true);
        if (x < u.bbox.left || x > u.bbox.left + u.bbox.width) continue;
        ctx.beginPath();
        ctx.moveTo(x, y - r);
        ctx.lineTo(x + r, y);
        ctx.lineTo(x, y + r);
        ctx.lineTo(x - r, y);
        ctx.closePath();
        ctx.fill();
      }
      ctx.restore();
    };

    const opts: uPlot.Options = {
      width: host.clientWidth || 300,
      height,
      pxAlign: false,
      scales: { x: { time: true } },
      axes: [{ show: true }, { show: true }],
      cursor: {
        y: false,
        drag: { x: true, y: false, setScale: false },
      },
      series: [
        {},
        ...SERIES_DEFS.map((def) => ({
          label: def.label,
          paths: barsBuilder,
          fill: palette[def.colorKey],
          stroke: palette[def.colorKey],
          width: 1,
          points: { show: false },
        })),
      ],
      hooks: {
        draw: [drawMarkers],
        setSelect: [
          (u) => {
            const { left, width } = u.select;
            if (width <= 0) {
              setSelection(null);
              return;
            }
            const startVal = u.posToVal(left, "x") * 1000;
            const endVal = u.posToVal(left + width, "x") * 1000;
            setSelection({
              start_unix_ms: Math.min(startVal, endVal),
              end_unix_ms: Math.max(startVal, endVal),
            });
          },
        ],
      },
    };

    const seriesValues = SERIES_DEFS.map((def) => buckets.map((b) => b[def.key]));
    const { data, bands } = stackBuckets(xValues, seriesValues);
    opts.bands = bands;

    const u = new uPlot(opts, data, host);
    uplotRef.current = u;
    setSelection(null);

    const ro = new ResizeObserver(() => {
      const rect = host.getBoundingClientRect();
      u.setSize({ width: Math.max(50, rect.width), height: Math.max(50, rect.height) });
    });
    ro.observe(host);

    return () => {
      ro.disconnect();
      u.destroy();
      uplotRef.current = null;
    };
    // Rebuilt only when the bucketed x-domain, bucket size or theme change -
    // count updates for the same domain are pushed via `setData` below, and
    // the reliability marker overlay is read live from `markersRef` inside
    // `drawMarkers` so toggling it doesn't need a rebuild (and doesn't lose
    // the current brush selection).
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [theme.id, bucketSize, domainStart, domainEnd, xValues.length, height]);

  useEffect(() => {
    if (buckets.length === 0) return;
    const seriesValues = SERIES_DEFS.map((def) => buckets.map((b) => b[def.key]));
    const { data } = stackBuckets(xValues, seriesValues);
    uplotRef.current?.setData(data);
  }, [buckets, xValues]);

  useEffect(() => {
    uplotRef.current?.redraw();
  }, [showReliability, reliabilityEvents]);

  const reliabilityEmpty = showReliability && reliabilityEvents.length === 0;

  const clearSelection = () => {
    uplotRef.current?.setSelect({ left: 0, top: 0, width: 0, height: 0 });
  };

  if (buckets.length === 0) {
    return (
      <div className="au-timeline-chart au-timeline-chart--empty" style={{ height }}>
        No install activity in this range
      </div>
    );
  }

  return (
    <div className="au-timeline-chart">
      <div className="au-timeline-chart__host" ref={hostRef} style={{ height }} />

      <div className="au-timeline-chart__footer">
        <ul className="au-timeline-chart__legend" aria-label="Timeline chart legend">
          {SERIES_DEFS.map((def) => (
            <li key={def.key} className="au-timeline-chart__legend-item">
              <span
                className="au-timeline-chart__legend-swatch"
                style={{ backgroundColor: paletteFromTheme(theme)[def.colorKey] }}
              />
              {def.label}
            </li>
          ))}
          {showReliability && (
            <li className="au-timeline-chart__legend-item">
              <span
                className="au-timeline-chart__legend-swatch au-timeline-chart__legend-swatch--marker"
                style={{ backgroundColor: paletteFromTheme(theme).marker }}
              />
              Reliability event
            </li>
          )}
        </ul>

        {selection && (
          <div className="au-timeline-chart__selection">
            <span>
              {formatSelectionBound(selection.start_unix_ms)} -{" "}
              {formatSelectionBound(selection.end_unix_ms)}
            </span>
            <button type="button" onClick={clearSelection}>
              Clear selection
            </button>
          </div>
        )}
      </div>

      {reliabilityEmpty && (
        <p className="au-timeline-chart__reliability-empty">
          No crashes or hangs recorded in this range.
        </p>
      )}
    </div>
  );
}
