import { COMPACT_DEFAULT_TILE_IDS } from "../../lib/tiles";
import type { WidgetBodyProps } from "../../registry/types";
import { TileStrip } from "../shared/TileStrip";

/** Compact vertical (plan 6-14): the same values as compact horizontal, stacked in a narrow column. */
export function CompactVerticalBody(props: WidgetBodyProps) {
  return (
    <TileStrip
      {...props}
      defaultTileIds={COMPACT_DEFAULT_TILE_IDS}
      includeDisks={false}
      direction="column"
      tileSize="compact"
    />
  );
}
