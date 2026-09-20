import type { WidgetTypeDefinition } from "../../registry/types";
import { FullBody } from "./FullBody";
import { FullSettingsEditor } from "./FullSettingsEditor";

/**
 * `minSize` derivation: the default set is 8 static tiles
 * (`FULL_DEFAULT_TILE_IDS`) plus one per drive (`resolveTileIds`,
 * `includeDisks`); two drives is a realistic maximum for a desktop or
 * laptop (system + data drive), so 10 tiles. Each full tile has a 72px
 * `min-width` in a 4px-gap flex row (`shared/tiles.css`):
 * `10 * 72 + 9 * 4 = 756px` of tiles, plus the widget's own chrome
 * (`.au-widget-host` padding, `.au-widget-frame` border,
 * `.au-widget-frame__body` padding - 16px total per `widgets.css`) = 772px,
 * rounded up to 780px for a small margin. `defaultSize` is set to the same
 * value: a new widget starts at exactly its minimum rather than at a size
 * that would immediately get clamped up.
 */
export const widgetType: WidgetTypeDefinition = {
  kind: "full",
  label: "Full strip",
  description: "A horizontal strip of CPU, memory, GPU, network and drive tiles",
  defaultSize: { width: 780, height: 110 },
  minSize: { width: 780, height: 110 },
  defaultSettings: { tiles: null },
  order: 100,
  Body: FullBody,
  SettingsEditor: FullSettingsEditor,
};
