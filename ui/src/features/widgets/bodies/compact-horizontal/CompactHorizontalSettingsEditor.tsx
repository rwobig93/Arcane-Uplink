import type { WidgetSettingsEditorProps } from "../../registry/types";
import { TileSettingsEditor } from "../shared/TileSettingsEditor";
import { COMPACT_DEFAULT_TILE_IDS } from "../../lib/tiles";

export function CompactHorizontalSettingsEditor(props: WidgetSettingsEditorProps) {
  return (
    <TileSettingsEditor {...props} defaultTileIds={COMPACT_DEFAULT_TILE_IDS} includeDisks={false} />
  );
}
