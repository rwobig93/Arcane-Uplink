import type { TilePreviewProps } from "../../registry/types";
import { Tile } from "./Tile";

/**
 * `TilePickerCapability.Preview` factory for every tile-strip type (17-8 Defect 2): the real
 * `Tile` component at the size this SPECIFIC type actually renders it in production - `full` at
 * `size="full"`, both compact kinds at `size="compact"` - rather than the picker hardcoding
 * `size="compact"` for every type regardless of what it renders (the original bug: `full`'s own
 * preview looked like a compact tile even though `FullBody` renders at full size).
 */
function createStripTilePreview(size: "full" | "compact") {
  return function StripTilePreview({ tile, chartScale }: TilePreviewProps) {
    return <Tile tile={tile} ts={null} size={size} seed={null} chartScale={chartScale} />;
  };
}

export const FULL_STRIP_TILE_PREVIEW = createStripTilePreview("full");
export const COMPACT_STRIP_TILE_PREVIEW = createStripTilePreview("compact");
