import type { WidgetSettingsEditorProps } from "../../registry/types";
import { TileSettingsEditor } from "../shared/TileSettingsEditor";
import { COMPACT_STRIP_TILE_PREVIEW } from "../shared/TilePreview";
import { COMPACT_DEFAULT_TILE_IDS } from "../../lib/tiles";
import { TILE_MIN_WIDTH } from "./constants";

export function CompactHorizontalSettingsEditor(props: WidgetSettingsEditorProps) {
  return (
    <TileSettingsEditor
      {...props}
      defaultTileIds={COMPACT_DEFAULT_TILE_IDS}
      includeDisks={false}
      Preview={COMPACT_STRIP_TILE_PREVIEW}
      percentTilesOnly={false}
      chartScaleApplies
      // 19-6: already matched `TILE_MIN_WIDTH` (64x36) before this item - the compact kinds were
      // never the overflow half of the defect, only `full`/gauges were. Kept explicit (not a bare
      // 64 literal) so the two never drift again.
      previewSize={{ width: TILE_MIN_WIDTH, height: 36 }}
    />
  );
}
