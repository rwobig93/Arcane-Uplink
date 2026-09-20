import { useMemo } from "react";

// Imported by path (not the `../../../../design` barrel) so this widget
// window's script never statically pulls in the design system's effects
// layer (OGL) - see item 7-5.
import { TimeSeries, type TimeSeriesSeries } from "../../../../design/components/TimeSeries";
import { useTheme } from "../../../../design/theme/ThemeContext";
import {
  useTileSparkline,
  type SparklineSample,
  type SparklineSeed,
} from "../../hooks/useTileSparkline";
import { tileGroupChartColor, tileGroupColor, type TileValue } from "../../lib/tiles";

export interface TileProps {
  tile: TileValue;
  /** The feed snapshot's own timestamp, shared by every tile in one tick - see
   * `useTileSparkline`'s docs on timestamping from source data, not the wall clock. */
  ts: number | null;
  size: "full" | "compact";
  /** This tile's share of the host's history seed, or `null` when none was seeded. */
  seed?: SparklineSeed | null;
}

/** Matches 6-9's `OverviewHud` ring window, and the window the host seeds (`seed.rs`). */
const SPARKLINE_WINDOW_MS = 5 * 60_000;

/** Pins the sparkline's y-axis to 0-100 for percentage tiles (cpu/memory/gpu load, GPU VRAM,
 * disk usage) - see `TimeSeries`'s `yRange` doc comment for why. `TileValue` carries no `unit`
 * field to key off of, so this reads the one signal `tiles.ts` already guarantees is unique to
 * its `percent()` formatter: the `%` suffix on `value`. That's narrower than mirroring `tiles.ts`'s
 * id list here, and it never drifts out of sync with it. */
const PERCENT_Y_RANGE: [number, number] = [0, 100];

function percentYRange(tile: TileValue): [number, number] | undefined {
  return tile.value.endsWith("%") ? PERCENT_Y_RANGE : undefined;
}

/**
 * One metric tile (plan 6-14): a coloured border keyed by the tile's group, a mini sparkline and
 * the current value below. Reused by every layout (full strip, compact horizontal/vertical)
 * rather than copied per type - see `TileStrip`.
 */
export function Tile({ tile, ts, size, seed = null }: TileProps) {
  const sample = useMemo<SparklineSample | null>(
    () => (tile.raw === null || ts === null ? null : { ts, value: tile.raw }),
    [tile.raw, ts],
  );
  const sparkline = useTileSparkline(sample, SPARKLINE_WINDOW_MS, seed);
  const { theme } = useTheme();
  const color = tileGroupColor(tile.group);
  // uPlot's `stroke` is a canvas drawing property - it never resolves `var(...)`, so the chart
  // needs the theme's concrete colour rather than the CSS var used for the (DOM) border below.
  const chartColor = tileGroupChartColor(tile.group, theme);
  // Stable identity across data updates - see TimeSeries.tsx, which rebuilds its uPlot chart
  // whenever `series` changes; only `data` should change on every tick.
  const series = useMemo<TimeSeriesSeries[]>(
    () => [{ label: tile.label, color: chartColor }],
    [tile.label, chartColor],
  );

  return (
    <div className={`au-widget-tile au-widget-tile--${size}`} style={{ borderColor: color }}>
      <span className="au-widget-tile__label">{tile.label}</span>
      <div className="au-widget-tile__chart">
        <TimeSeries
          data={sparkline.data}
          series={series}
          height={size === "full" ? 32 : 18}
          yRange={percentYRange(tile)}
          empty={sparkline.length < 2}
          emptyMessage=""
        />
      </div>
      <span className="au-widget-tile__value">{tile.value}</span>
    </div>
  );
}
