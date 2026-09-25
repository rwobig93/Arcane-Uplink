import { useTileSeeds } from "../../hooks/useTileSeeds";
import { buildTiles, resolveChartScale, resolveTileIds } from "../../lib/tiles";
import type { WidgetBodyProps } from "../../registry/types";
import { Tile } from "./Tile";
import "./tiles.css";

export interface TileStripProps extends WidgetBodyProps {
  defaultTileIds: readonly string[];
  /** Whether the type's default set also includes one tile per currently reported drive. */
  includeDisks: boolean;
  direction: "row" | "column";
  tileSize: "full" | "compact";
}

/**
 * Shared body for every tile-based widget type (plan 6-14 steps 1-2): resolves the widget's
 * configured tile ids against the live feed snapshot and lays out one `Tile` per entry, either
 * as a row (full strip, compact horizontal) or a column (compact vertical).
 */
export function TileStrip({
  widget,
  feed,
  defaultTileIds,
  includeDisks,
  direction,
  tileSize,
}: TileStripProps) {
  const tileIds = resolveTileIds(defaultTileIds, widget.settings, feed.snapshot, includeDisks);
  const tiles = buildTiles(feed.snapshot, tileIds);
  const ts = feed.snapshot?.ts_unix_ms ?? null;
  const seeds = useTileSeeds(feed.seed, feed.snapshot, tileIds);
  const chartScale = resolveChartScale(widget.settings);

  return (
    <div className={`au-widget-tiles au-widget-tiles--${direction}`}>
      {tiles.map((tile) => (
        <Tile
          key={tile.id}
          tile={tile}
          ts={ts}
          size={tileSize}
          seed={seeds.pointsFor(tile.id)}
          chartScale={chartScale}
        />
      ))}
    </div>
  );
}
