export interface PointCountOptions {
  /** Minimum horizontal pixels per rendered point; below this, points are visually indistinguishable. Default 2. */
  minPxPerPoint?: number;
  /** Floor on the returned count, regardless of width. Default 2 (a line needs at least 2 points). */
  minPoints?: number;
  /** Ceiling on the returned count, regardless of width (e.g. a data-source's max retention). */
  maxPoints?: number;
}

/**
 * Given a chart's rendered pixel width, returns how many data points are
 * actually useful to retain/plot - exported for feature teams (item 1-5+)
 * building `TimeSeries` data sources, so they don't retain/transfer far
 * more points than the chart can visually resolve (e.g. 3600 points
 * crammed into a 300px-wide sparkline, as the spike's `ChartsGrid` did
 * deliberately as a worst case).
 *
 * `pixelWidth <= 0` (not yet laid out) returns `minPoints`.
 */
export function pointCountFromPixelWidth(
  pixelWidth: number,
  options: PointCountOptions = {},
): number {
  const { minPxPerPoint = 2, minPoints = 2, maxPoints = Number.POSITIVE_INFINITY } = options;
  if (!Number.isFinite(pixelWidth) || pixelWidth <= 0) return minPoints;
  const raw = Math.floor(pixelWidth / minPxPerPoint);
  return Math.min(maxPoints, Math.max(minPoints, raw));
}
