import type { WidgetSettingsEditorProps } from "../../registry/types";
import { TileSettingsEditor } from "../shared/TileSettingsEditor";
import { GAUGE_PREVIEW_SIZE, GaugesTilePreview } from "./GaugesTilePreview";

/** A new gauges widget's starting selection (Decision 3) - a small, curated set rather than
 * every percent-shaped tile at once. `TileSettingsEditor`'s picker itself now only OFFERS
 * percent-shaped ids (`tilePicker.percentTilesOnly` in `./index.ts`, matching `GaugesBody`'s own
 * `isPercentTileId` render-side filter - 17-7/17-8), so any other percent-shaped tile the user
 * adds still renders too; this only bounds what a brand-new widget starts with. */
const GAUGE_DEFAULT_TILE_IDS = ["cpu-load", "memory", "gpu-load"] as const;

export function GaugesSettingsEditor(props: WidgetSettingsEditorProps) {
  return (
    <TileSettingsEditor
      {...props}
      defaultTileIds={GAUGE_DEFAULT_TILE_IDS}
      includeDisks={false}
      Preview={GaugesTilePreview}
      percentTilesOnly
      chartScaleApplies={false}
      // 19-6: `Gauge` renders at a fixed `GAUGE_PREVIEW_SIZE` pixel `width`/`height` regardless of
      // its container, so the box must be exactly that size - the previous shared 64x36 strip box
      // let a 56px ring spill 20px into the next row.
      previewSize={{ width: GAUGE_PREVIEW_SIZE, height: GAUGE_PREVIEW_SIZE }}
    />
  );
}
