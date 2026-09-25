import type { WidgetSettingsEditorProps } from "../../registry/types";
import { TileSettingsEditor } from "../shared/TileSettingsEditor";
import { FULL_STRIP_TILE_PREVIEW } from "../shared/TilePreview";
import { FULL_DEFAULT_TILE_IDS } from "../../lib/tiles";

export function FullSettingsEditor(props: WidgetSettingsEditorProps) {
  return (
    <TileSettingsEditor
      {...props}
      defaultTileIds={FULL_DEFAULT_TILE_IDS}
      includeDisks
      Preview={FULL_STRIP_TILE_PREVIEW}
      percentTilesOnly={false}
      chartScaleApplies
    />
  );
}
