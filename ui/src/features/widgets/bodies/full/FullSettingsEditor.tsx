import type { WidgetSettingsEditorProps } from "../../registry/types";
import { TileSettingsEditor } from "../shared/TileSettingsEditor";
import { FULL_STRIP_TILE_PREVIEW } from "../shared/TilePreview";
import { FULL_DEFAULT_TILE_IDS } from "../../lib/tiles";
import { TILE_MIN_WIDTH } from "./constants";

export function FullSettingsEditor(props: WidgetSettingsEditorProps) {
  return (
    <TileSettingsEditor
      {...props}
      defaultTileIds={FULL_DEFAULT_TILE_IDS}
      includeDisks
      Preview={FULL_STRIP_TILE_PREVIEW}
      percentTilesOnly={false}
      chartScaleApplies
      // 19-6: the preview box's width must be at least `TILE_MIN_WIDTH` (`.au-widget-tile--full`'s
      // own `min-width`, `shared/tiles.css`) or the real `Tile` it renders overflows the box.
      // Height 36px is unchanged from 17-8 - a stacked full tile only fits below its `@container`
      // 68px threshold by switching to the side-by-side layout, which this height sits well under.
      previewSize={{ width: TILE_MIN_WIDTH, height: 36 }}
    />
  );
}
