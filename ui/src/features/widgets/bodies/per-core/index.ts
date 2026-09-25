import type { WidgetTypeDefinition } from "../../registry/types";
import { PerCoreBody } from "./PerCoreBody";

/**
 * `defaultSize`/`minSize` derivation: sized for a readable grid at a common 8-16 core count
 * (Decision 2/Step 1) without needing scroll on typical hardware - a higher core count still
 * renders correctly, just scrolls (`per-core.css`'s `overflow-y: auto`).
 *
 * Cell floor is `minmax(40px, 1fr)` at `28px` tall with a `3px` gap (`per-core.css`). At 16 cores,
 * 8 columns x 2 rows is a natural `auto-fill` fit: width `8 * 40 + 7 * 3 = 341px`, height
 * `2 * 28 + 1 * 3 = 59px` of grid content.
 *
 * Chrome (same widget-window chrome `full/index.ts` derives from, `widgets.css`): host padding
 * `2px` * 2 sides = `4px`, frame border `1px` * 2 sides = `2px`, frame body padding `3px 5px` -
 * horizontal `5px` * 2 = `10px`, vertical `3px` * 2 = `6px`. Horizontal chrome total `16px`,
 * vertical chrome total `12px`.
 *
 * `width = 341 + 16 = 357`, rounded up to `360` for a small margin.
 * `height = 59 + 12 = 71`, rounded up to `80` for a small margin.
 *
 * `minSize` mirrors `defaultSize` (same convention as `full`/`compact-horizontal`): a new widget
 * starts at exactly its minimum, and shrinking further is handled by the grid's own scroll rather
 * than a smaller floor.
 */
export const widgetType: WidgetTypeDefinition = {
  kind: "per-core",
  label: "Per-core load",
  description: "A labelled grid of each CPU core's current load",
  defaultSize: { width: 360, height: 80 },
  minSize: { width: 360, height: 80 },
  defaultSettings: null,
  order: 120,
  Body: PerCoreBody,
  // No `SettingsEditor`: nothing to configure - always shows every core, matching
  // `CpuHeatmap`'s own "no picker" precedent (Step 2).
};
