import type { WidgetTypeDefinition } from "../../registry/types";
import { CompactHorizontalBody } from "./CompactHorizontalBody";
import { CompactHorizontalSettingsEditor } from "./CompactHorizontalSettingsEditor";

/**
 * `minSize` derivation: the default set is `COMPACT_DEFAULT_TILE_IDS` (4
 * tiles, no drives auto-included). Each compact tile has a 52px `min-width`
 * in a 4px-gap flex row: `4 * 52 + 3 * 4 = 220px` of tiles, well inside the
 * existing 320px default, so the default already covers it - `minSize`
 * mirrors `defaultSize` rather than inventing a smaller number nothing else
 * confirms.
 */
export const widgetType: WidgetTypeDefinition = {
  kind: "compact-horizontal",
  label: "Compact (horizontal)",
  description: "A single row of key values with tiny sparklines",
  defaultSize: { width: 320, height: 64 },
  minSize: { width: 320, height: 64 },
  defaultSettings: { tiles: null },
  order: 110,
  Body: CompactHorizontalBody,
  SettingsEditor: CompactHorizontalSettingsEditor,
};
