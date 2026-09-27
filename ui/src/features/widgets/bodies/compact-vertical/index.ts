import type { WidgetTypeDefinition } from "../../registry/types";
// `TILE_MIN_WIDTH` is compact-horizontal's own constant, but both kinds render their tiles at
// `size="compact"` against the SAME `.au-widget-tile--compact` CSS floor (`shared/tiles.css`), so
// this kind's picker preview box must match it too (19-6) rather than hand-copying the literal.
// Imported from `constants` (not `../compact-horizontal`'s barrel) to avoid pulling in that
// module's own `index.ts`, which is unrelated to this file.
import { TILE_MIN_WIDTH } from "../compact-horizontal/constants";
import { COMPACT_STRIP_TILE_PREVIEW } from "../shared/TilePreview";
import { CompactVerticalBody } from "./CompactVerticalBody";
import { CompactVerticalSettingsEditor } from "./CompactVerticalSettingsEditor";

/**
 * `minSize` derivation: same 4-tile default set as compact-horizontal, but
 * stacked in a column (`tiles.css` has no per-tile `min-height`, so the
 * width-clipping defect this item fixes doesn't apply here) - `minSize`
 * mirrors the existing `defaultSize`, which already comfortably fits 4
 * stacked tiles.
 */
export const widgetType: WidgetTypeDefinition = {
  kind: "compact-vertical",
  label: "Compact (vertical)",
  description: "The same values stacked in a narrow column",
  defaultSize: { width: 140, height: 260 },
  minSize: { width: 140, height: 260 },
  defaultSettings: { tiles: null },
  order: 120,
  Body: CompactVerticalBody,
  SettingsEditor: CompactVerticalSettingsEditor,
  // 17-8: same tile-strip affordances as `full`/`compact-horizontal` - the stacked column layout
  // is `TileStrip`'s own `direction`, not a difference in how one tile previews.
  tilePicker: {
    Preview: COMPACT_STRIP_TILE_PREVIEW,
    percentTilesOnly: false,
    chartScaleApplies: true,
    // 19-6: same box as compact-horizontal's own picker - both render at `size="compact"` against
    // the shared `.au-widget-tile--compact` floor.
    previewSize: { width: TILE_MIN_WIDTH, height: 36 },
  },
};
