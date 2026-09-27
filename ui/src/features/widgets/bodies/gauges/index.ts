import type { WidgetTypeDefinition } from "../../registry/types";
import { GaugesBody } from "./GaugesBody";
import { GaugesSettingsEditor } from "./GaugesSettingsEditor";
import { GAUGE_PREVIEW_SIZE, GaugesTilePreview } from "./GaugesTilePreview";

/**
 * `defaultSize`/`minSize` derivation: the default set is all 3 gauges (CPU load, memory, GPU
 * load - Decision 3), each a `size={56}` `Gauge` ring (`gauges.css`'s `gap: 8px` flex row).
 *
 * Content width: `3 * 56 + 2 * 8 = 184px`. Content height: `56px` (a single row).
 *
 * Chrome (same widget-window chrome `full/index.ts`/`per-core/index.ts` derive from,
 * `widgets.css`): host padding `2px` * 2 = `4px`, frame border `1px` * 2 = `2px`, frame body
 * padding `3px 5px` - horizontal `5px` * 2 = `10px`, vertical `3px` * 2 = `6px`. Horizontal
 * chrome total `16px`, vertical chrome total `12px`.
 *
 * `width = 184 + 16 = 200`. `height = 56 + 12 = 68`, rounded up to `80` for a small margin
 * (labels wrap inside the ring, per `Gauge`'s own centered layout, but a little vertical slack
 * keeps a long label from touching the widget's edge).
 *
 * `minSize` mirrors `defaultSize` (same convention as `full`/`compact-horizontal`/`per-core`): a
 * new widget starts at exactly its minimum. A narrower selection (e.g. only "memory") simply
 * leaves the row less full - `gauges.css` centers it rather than stretching gauges to fill.
 */
export const widgetType: WidgetTypeDefinition = {
  kind: "gauges",
  label: "Gauges",
  description: "Circular gauges for CPU load, memory and GPU load",
  defaultSize: { width: 200, height: 80 },
  minSize: { width: 200, height: 80 },
  defaultSettings: { tiles: null },
  order: 130,
  Body: GaugesBody,
  SettingsEditor: GaugesSettingsEditor,
  // 17-8: gauges' own tile picker affordances - a real `Gauge` ring preview, the picker
  // restricted to percent-shaped tiles only (matching 17-7's `isPercentTileId` render-side
  // filter, so the picker never offers a tile `GaugesBody` would silently drop), and the
  // chart-scale control hidden (it only affects `Tile`'s y-axis, which a ring never has).
  tilePicker: {
    Preview: GaugesTilePreview,
    percentTilesOnly: true,
    chartScaleApplies: false,
    // 19-6: `Gauge` renders at a fixed `GAUGE_PREVIEW_SIZE` pixel `width`/`height` regardless of
    // its container, so the box must be exactly that size - the previous shared 64x36 strip box
    // let a 56px ring spill 20px into the next row.
    previewSize: { width: GAUGE_PREVIEW_SIZE, height: GAUGE_PREVIEW_SIZE },
  },
};
