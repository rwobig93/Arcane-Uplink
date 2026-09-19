import { useMemo } from "react";
import type uPlot from "uplot";

// Imported by path (not the `../../../../design` barrel) so this widget
// window's script never statically pulls in the design system's effects
// layer (OGL) - see item 7-5.
import { TimeSeries, type TimeSeriesSeries } from "../../../../design/components/TimeSeries";
import {
  useSparklineBuffer,
  type SparklinePoint,
} from "../../../resources/hooks/useSparklineBuffer";
import { tileGroupColor, type TileValue } from "../../lib/tiles";

export interface TileProps {
  tile: TileValue;
  /** The feed snapshot's own timestamp, shared by every tile in one tick - see
   * `useSparklineBuffer`'s docs on timestamping from source data, not the wall clock. */
  ts: number | null;
  size: "full" | "compact";
}

/**
 * Matches 6-9's `OverviewHud` ring window, but live-only: widget windows never open their own
 * pillar subscription (data comes only from the shared `widgets://feed` broadcast - see
 * `WidgetHost`), so this can't seed from stored history the way `useSeededSparkline` does.
 */
const SPARKLINE_WINDOW_MS = 5 * 60_000;

function sparklineData(buffer: SparklinePoint[]): uPlot.AlignedData {
  return [buffer.map((point) => point.ts / 1000), buffer.map((point) => point.value)];
}

/**
 * One metric tile (plan 6-14): a coloured border keyed by the tile's group, a mini sparkline and
 * the current value below. Reused by every layout (full strip, compact horizontal/vertical)
 * rather than copied per type - see `TileStrip`.
 */
export function Tile({ tile, ts, size }: TileProps) {
  const point = useMemo<SparklinePoint | null>(
    () => (tile.raw === null || ts === null ? null : { ts, value: tile.raw }),
    [tile.raw, ts],
  );
  const buffer = useSparklineBuffer(point, SPARKLINE_WINDOW_MS);
  const color = tileGroupColor(tile.group);
  // Stable identity across data updates - see TimeSeries.tsx, which rebuilds its uPlot chart
  // whenever `series` changes; only `data` should change on every tick.
  const series = useMemo<TimeSeriesSeries[]>(
    () => [{ label: tile.label, color }],
    [tile.label, color],
  );

  return (
    <div className={`au-widget-tile au-widget-tile--${size}`} style={{ borderColor: color }}>
      <span className="au-widget-tile__label">{tile.label}</span>
      <TimeSeries
        data={sparklineData(buffer)}
        series={series}
        height={size === "full" ? 32 : 18}
        empty={buffer.length < 2}
        emptyMessage=""
      />
      <span className="au-widget-tile__value">{tile.value}</span>
    </div>
  );
}
