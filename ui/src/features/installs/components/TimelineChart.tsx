import "uplot/dist/uPlot.min.css";
import uPlot from "uplot";
import { useEffect, useMemo, useRef, useState } from "react";

import { useTheme } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import { nextBucketStart, type BucketSize, type InstallBucket } from "../lib/buckets";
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
  /**
   * Index into `buckets`/`xValues` of the bucket currently under the
   * pointer, or `null` when the pointer is outside the plot area (uPlot's
   * own `cursor.idx`/`legend.idx` convention - see the `setLegend` hook
   * below). Deliberately not read from `u.data[i][idx]`, which holds
   * `stackBuckets`' cumulative stacked values, not the raw per-bucket
   * counts the footer needs to show.
   */
  const [hoverIdx, setHoverIdx] = useState<number | null>(null);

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

  /**
   * Read live inside `setSelect` below (same pattern as `markersRef`) rather
   * than closing over `buckets` directly - the construction effect this hook
   * lives in only reruns on a domain/bucket-size change, not on every bucket
   * count update, so a plain closure would read a stale array reference.
   * Stale bucket *values* would be harmless here (only `start_unix_ms`
   * matters, which cannot change for a stable domain/bucketSize), but this
   * ref avoids relying on that invariant.
   */
  const bucketsRef = useRef<InstallBucket[]>(buckets);
  useEffect(() => {
    bucketsRef.current = buckets;
  }, [buckets]);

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
    // `align: 1` left-anchors each bar at its x-value (bucket start) instead
    // of uPlot's default `align: 0` centring - confirmed against
    // `uPlot.esm.js`'s `xShift` formula: `_align == _dirX` (both `1` under
    // the default left-to-right x scale) resolves `xShift` to `0`, so a bar
    // is drawn spanning `[xPos, xPos + barWid]`, matching each bucket's real
    // `[start_unix_ms, nextBucketStart)` data window instead of straddling
    // it. Companion to the `setSelect` bucket-snap below (14-12) - without
    // this, bars would still be visually centred even though the selection
    // now snaps to true bucket edges.
    const barsBuilder = uPlot.paths.bars!({ size: [0.6, 100], align: 1 });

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
      // uPlot draws axes to canvas and never resolves `var(...)`, so a caller
      // that turns axes on needs the theme's concrete colour here or it
      // silently falls back to uPlot's hardcoded black default (mirrors
      // `TimeSeries.tsx`'s axis stroke, though the two are fixed
      // independently - see item 9-7).
      axes: [
        {
          show: true,
          stroke: theme.colors.text.secondary,
          grid: { stroke: theme.colors.border.default, width: 1 },
          ticks: { stroke: theme.colors.border.default, width: 1 },
        },
        {
          show: true,
          stroke: theme.colors.text.secondary,
          grid: { stroke: theme.colors.border.default, width: 1 },
          ticks: { stroke: theme.colors.border.default, width: 1 },
        },
      ],
      // The app renders its own legend in the footer below the chart
      // (SERIES_DEFS list further down) - uPlot's built-in legend is a
      // single native `<table>` that is simultaneously the series-toggle
      // row, the "Time: ..." hover readout and the per-series value
      // readout. Left on, it renders in normal flow inside the fixed-height
      // host and overflows onto that React footer. Turning it off drops all
      // three of those built-in behaviours; the hover readout is restored
      // below via the `setLegend` hook, which drives the React footer's own
      // `au-timeline-chart__hover` block instead (reserved layout space, so
      // it can't overflow onto anything). Series toggling is not restored -
      // nothing else in this chart relied on it.
      legend: { show: false },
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
        // Fires only when uPlot's resolved data index actually changes (not
        // on every mousemove - see the `shouldSetLegend` gating in
        // `uPlot.esm.js`'s `updateCursor()`), and that gating is independent
        // of `legend.show`, so this stays cheap even with the built-in
        // legend turned off above. `idx` is `null` whenever the pointer is
        // outside the plot area or there's no data in range - never a
        // fabricated bucket - so a single `setState` call is all this needs.
        setLegend: [
          (u) => {
            setHoverIdx(u.legend.idx ?? null);
          },
        ],
        setSelect: [
          (u) => {
            const { left, width } = u.select;
            if (width <= 0) {
              setSelection(null);
              return;
            }
            const startVal = u.posToVal(left, "x") * 1000;
            const endVal = u.posToVal(left + width, "x") * 1000;
            const dragStart = Math.min(startVal, endVal);
            const dragEnd = Math.max(startVal, endVal);
            // Snap to real bucket boundaries (14-12 brush fix) rather than
            // emitting the raw `posToVal` timestamps directly: a bar is
            // drawn left-anchored at `bucket.start_unix_ms` (see `align: 1`
            // above) and represents the data window
            // `[start_unix_ms, nextBucketStart)`, so the selection a drag
            // produces must be built from the same bucket boundaries the
            // chart is already rendering, not an independent pixel-to-value
            // conversion - that's what let this go wrong before (the pixel
            // scale was always internally consistent, it just didn't line up
            // with where bars were painted). Finds every bucket overlapping
            // the drag's `[dragStart, dragEnd)` window and spans from the
            // first overlapping bucket's start to the last overlapping
            // bucket's end, so it can't drift from what's on screen
            // regardless of bucket width.
            const overlapping = bucketsRef.current.filter((bucket) => {
              const bucketEnd = nextBucketStart(bucket.start_unix_ms, bucketSize);
              return bucket.start_unix_ms < dragEnd && bucketEnd > dragStart;
            });
            if (overlapping.length === 0) {
              setSelection(null);
              return;
            }
            const firstBucket = overlapping[0]!;
            const lastBucket = overlapping[overlapping.length - 1]!;
            setSelection({
              start_unix_ms: firstBucket.start_unix_ms,
              end_unix_ms: nextBucketStart(lastBucket.start_unix_ms, bucketSize),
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
    // A rebuild means a new x-domain/bucket set, so any previously hovered
    // index no longer necessarily names the same bucket - drop it rather
    // than risk showing a stale readout against the new data.
    setHoverIdx(null);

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

  // Repaints the marker overlay (drawn imperatively in the `draw` hook from
  // `markersRef`, not as a uPlot series - see `MARKER_ROW_PX` above) when the
  // reliability toggle or its data changes, without rebuilding the chart or
  // losing the current brush selection.
  //
  // `redraw(true)` (the no-args default) calls uPlot's internal
  // `_setScale(xScaleKey, scaleX.min, scaleX.max)`, which re-applies
  // whatever is *currently* in `scaleX.min`/`max`. On the very first commit
  // - construction, `setData` and this effect all run in the same React
  // commit, before uPlot's own microtask-deferred `_commit()` has applied
  // its pending, correctly-ranged scale - `scaleX.min`/`max` are still
  // `null`, so that call clobbers the pending range with `null..null`
  // permanently (uPlot's `setScales()` only re-ranges when `psc.min` is
  // non-null, so it never recovers). `redraw(false)` instead just re-queues
  // uPlot's own commit/paint pass (repainting from cached series paths) and
  // never touches the scale, so it's safe to call on every mount.
  useEffect(() => {
    uplotRef.current?.redraw(false);
  }, [showReliability, reliabilityEvents]);

  const reliabilityEmpty = showReliability && reliabilityEvents.length === 0;

  const clearSelection = () => {
    uplotRef.current?.setSelect({ left: 0, top: 0, width: 0, height: 0 });
  };

  // `hoverIdx` is only ever set from a real uPlot data index (see the
  // `setLegend` hook above), but guard against it outliving a `buckets`
  // array that shrank out from under it (e.g. a range change lands between
  // the hook firing and this render) - fall back to no readout rather than
  // reading a stale/out-of-bounds bucket.
  const hoveredBucket =
    hoverIdx !== null && hoverIdx >= 0 && hoverIdx < buckets.length ? buckets[hoverIdx] : null;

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
        {hoveredBucket ? (
          <div className="au-timeline-chart__hover" aria-label="Hovered bucket">
            <span className="au-timeline-chart__hover-time">
              {formatSelectionBound(hoveredBucket.start_unix_ms)}
            </span>
            <ul className="au-timeline-chart__hover-values">
              {SERIES_DEFS.map((def) => (
                <li key={def.key} className="au-timeline-chart__legend-item">
                  <span
                    className="au-timeline-chart__legend-swatch"
                    style={{ backgroundColor: paletteFromTheme(theme)[def.colorKey] }}
                  />
                  {def.label}: {hoveredBucket[def.key]}
                </li>
              ))}
            </ul>
          </div>
        ) : (
          <>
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
          </>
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
