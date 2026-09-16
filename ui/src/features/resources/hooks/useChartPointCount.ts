import { useEffect, useRef, useState, type RefObject } from "react";

import type { PointCountOptions } from "../../../design";
import { pointCountForChart } from "../lib/chartPointCount";
import type { HistoryRangeId } from "../lib/timeRanges";

export interface UseChartPointCountResult {
  /** Attach to the chart's measured container. */
  containerRef: RefObject<HTMLDivElement | null>;
  /** Last measured pixel width (0 before first layout/observation). */
  width: number;
  /** Point count to request for the current width + range - see `pointCountForChart`. */
  pointCount: number;
}

/**
 * DOM-measuring wrapper around `pointCountForChart` (plan step 3): tracks
 * the container's rendered pixel width via `ResizeObserver`, recomputing
 * the point count on every resize and range change.
 */
export function useChartPointCount(
  rangeId: HistoryRangeId,
  options?: PointCountOptions,
): UseChartPointCountResult {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const [width, setWidth] = useState(0);

  useEffect(() => {
    const el = containerRef.current;
    if (!el) return;
    setWidth(el.getBoundingClientRect().width);
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver((entries) => {
      const entry = entries[0];
      if (entry) setWidth(entry.contentRect.width);
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  return { containerRef, width, pointCount: pointCountForChart(width, rangeId, options) };
}
