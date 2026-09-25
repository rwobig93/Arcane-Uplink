import type { WidgetSettingsEditorProps } from "../../registry/types";
import { TileSettingsEditor } from "../shared/TileSettingsEditor";

/** The three ids `GaugesBody` can show a ring for (Decision 3) - `TileSettingsEditor` itself
 * still lists every static/drive tile id available, but `GaugesBody` only ever renders one of
 * these three regardless of what else gets checked, so the picker stays consistent with the
 * tile-strip types' settings storage/semantics without inventing a fourth, scoped-down shape. */
const GAUGE_DEFAULT_TILE_IDS = ["cpu-load", "memory", "gpu-load"] as const;

export function GaugesSettingsEditor(props: WidgetSettingsEditorProps) {
  return (
    <TileSettingsEditor {...props} defaultTileIds={GAUGE_DEFAULT_TILE_IDS} includeDisks={false} />
  );
}
