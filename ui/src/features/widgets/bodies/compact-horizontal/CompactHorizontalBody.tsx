import { COMPACT_DEFAULT_TILE_IDS } from "../../lib/tiles";
import type { WidgetBodyProps } from "../../registry/types";
import { TileStrip } from "../shared/TileStrip";

/** Compact horizontal (plan 6-14): a single row of key values with tiny sparklines. */
export function CompactHorizontalBody(props: WidgetBodyProps) {
  return (
    <TileStrip
      {...props}
      defaultTileIds={COMPACT_DEFAULT_TILE_IDS}
      includeDisks={false}
      direction="row"
      tileSize="compact"
    />
  );
}
