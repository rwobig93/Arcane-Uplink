import type { WidgetSettingsEditorProps } from "../../registry/types";
import { TileSettingsEditor } from "../shared/TileSettingsEditor";
import { COMPACT_STRIP_TILE_PREVIEW } from "../shared/TilePreview";
import { COMPACT_DEFAULT_TILE_IDS } from "../../lib/tiles";
import { TILE_MIN_WIDTH } from "../compact-horizontal/constants";

export function CompactVerticalSettingsEditor(props: WidgetSettingsEditorProps) {
  return (
    <TileSettingsEditor
      {...props}
      defaultTileIds={COMPACT_DEFAULT_TILE_IDS}
      includeDisks={false}
      Preview={COMPACT_STRIP_TILE_PREVIEW}
      percentTilesOnly={false}
      chartScaleApplies
      // 19-6: same box as compact-horizontal's own picker - both render at `size="compact"`
      // against the shared `.au-widget-tile--compact` floor.
      previewSize={{ width: TILE_MIN_WIDTH, height: 36 }}
    />
  );
}
