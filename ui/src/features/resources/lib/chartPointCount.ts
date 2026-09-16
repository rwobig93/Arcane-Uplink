import { pointCountFromPixelWidth, type PointCountOptions } from "../../../design";
import { maxPointsForRange, type HistoryRangeId } from "./timeRanges";

/**
 * Range-to-point-count logic (plan step 3): the pixel-width-derived count
 * (`pointCountFromPixelWidth`, design system) capped at how many samples the
 * selected range could actually contain at its rollup tier's granularity
 * (`maxPointsForRange`) - so charts never request a full un-ranged history
 * query, per the plan's caveats. Pure so it's testable without mounting a
 * component or a `ResizeObserver` - see `hooks/useChartPointCount.ts` for
 * the DOM-measuring wrapper around this.
 */
export function pointCountForChart(
  pixelWidth: number,
  rangeId: HistoryRangeId,
  options?: PointCountOptions,
): number {
  return Math.min(pointCountFromPixelWidth(pixelWidth, options), maxPointsForRange(rangeId));
}
