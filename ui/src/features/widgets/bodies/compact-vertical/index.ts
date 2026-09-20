import type { WidgetTypeDefinition } from "../../registry/types";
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
};
