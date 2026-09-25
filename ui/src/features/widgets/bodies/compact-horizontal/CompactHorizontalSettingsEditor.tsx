import type { WidgetSettingsEditorProps } from "../../registry/types";
import { TileSettingsEditor } from "../shared/TileSettingsEditor";
import { COMPACT_STRIP_TILE_PREVIEW } from "../shared/TilePreview";
import { COMPACT_DEFAULT_TILE_IDS } from "../../lib/tiles";

export function CompactHorizontalSettingsEditor(props: WidgetSettingsEditorProps) {
  return (
    <TileSettingsEditor
      {...props}
      defaultTileIds={COMPACT_DEFAULT_TILE_IDS}
      includeDisks={false}
      Preview={COMPACT_STRIP_TILE_PREVIEW}
      percentTilesOnly={false}
      chartScaleApplies
    />
  );
}
