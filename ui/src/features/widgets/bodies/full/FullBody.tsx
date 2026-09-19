import { FULL_DEFAULT_TILE_IDS } from "../../lib/tiles";
import type { WidgetBodyProps } from "../../registry/types";
import { TileStrip } from "../shared/TileStrip";

/**
 * Full strip (plan 6-14): a horizontal row of GPU/CPU/memory/network tiles plus one per drive,
 * each with a bordered sparkline and its current value.
 */
export function FullBody(props: WidgetBodyProps) {
  return (
    <TileStrip
      {...props}
      defaultTileIds={FULL_DEFAULT_TILE_IDS}
      includeDisks
      direction="row"
      tileSize="full"
    />
  );
}
