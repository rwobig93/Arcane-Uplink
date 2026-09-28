import type { WidgetTypeDefinition } from "../../registry/types";
import { FULL_DEFAULT_TILE_IDS, resolveTileIds } from "../../lib/tiles";
import { FULL_STRIP_TILE_PREVIEW } from "../shared/TilePreview";
import { TILE_MIN_WIDTH } from "./constants";
import { FullBody } from "./FullBody";
import { FullSettingsEditor } from "./FullSettingsEditor";

export { TILE_MIN_WIDTH };

const TILE_GAP = 4;
/** The widget's own chrome (`.au-widget-host` padding, `.au-widget-frame`
 * border, `.au-widget-frame__body` padding - 16px total per `widgets.css`). */
const CHROME_WIDTH = 16;
/** Small margin above the bare arithmetic result, kept from the original
 * static derivation (originally `10 * 72 + 9 * 4 + 16 = 772`, rounded up to 780 with an 8px
 * margin; now `10 * 88 + 9 * 4 + 16 = 932`, `+ 8 = 940` - see `MIN_SIZE`). */
const WIDTH_MARGIN = 8;

/**
 * `minWidthForTileCount`: the true minimum width for a full-strip widget
 * showing exactly `count` tiles - `TILE_MIN_WIDTH` per tile, `TILE_GAP`
 * between every pair, plus the fixed chrome and margin. Generalises the
 * static 780px default (originally derived for a fixed 10-tile assumption:
 * 8 static tiles + up to 2 drives) into a function of the widget's ACTUAL
 * configured tile count, since a user can select more tiles than that
 * assumption via the settings picker (`resolveTileIds`'s `tiles` override) -
 * see `WidgetHost`'s `liveMinSize` call, which recomputes and pushes this
 * live whenever the widget's settings change instead of only at creation.
 */
export function minWidthForTileCount(count: number): number {
  const tiles = Math.max(count, 0);
  return tiles * TILE_MIN_WIDTH + Math.max(tiles - 1, 0) * TILE_GAP + CHROME_WIDTH + WIDTH_MARGIN;
}

/**
 * Height 48 = the same 12px vertical chrome `minWidthForTileCount` accounts
 * for on the width axis (`.au-widget-host` padding 2+2, `.au-widget-frame`
 * border 1+1, `.au-widget-frame__body` padding 3+3 - `widgets.css`) plus a
 * 36px tile row, the same compact tile height already used everywhere else
 * a "short graph beside the label/value" full tile is rendered
 * (`tilePicker.previewSize` below, and `compact-horizontal`'s own preview
 * box). 36px sits well under `tiles.css`'s shared 68px `@container au-tile`
 * threshold, so the existing side-by-side layout (graph right, name+value
 * left) activates immediately at this floor with no CSS change needed -
 * unlike the old 110px floor (98px tile height), which never crossed 68px
 * and so never showed it (item 20-7). Raised from the old 110 only by
 * `WidgetGeometry::effective_min` in `config.rs`, which floors every widget
 * at 40px regardless - 48 already clears that.
 */
const MIN_SIZE = { width: 940, height: 48 };

/**
 * `minSize`/`defaultSize` (the CREATE-time default, still correct for a
 * brand-new widget at `FULL_DEFAULT_TILE_IDS` + up to 2 drives = 10 tiles,
 * `minWidthForTileCount(10) === 940` - raised from 780 by 17-7's wider tile floor) stay
 * static; `liveMinSize` is the
 * live-recompute path for a widget whose configured tile count has since
 * grown past that assumption. `snapshot: null` is safe here even though
 * `resolveTileIds` can add one tile per drive when disks are included: that
 * branch is only reached for the untouched default (`settings.tiles ===
 * null`), which the static `MIN_SIZE` already covers; an explicit `tiles`
 * override (the case this exists to fix) is returned as-is, unaffected by
 * the snapshot.
 */
function liveMinSize(settings: unknown): { width: number; height: number } {
  const count = resolveTileIds(FULL_DEFAULT_TILE_IDS, settings, null, true).length;
  return { width: minWidthForTileCount(count), height: MIN_SIZE.height };
}

export const widgetType: WidgetTypeDefinition = {
  kind: "full",
  label: "Full strip",
  description: "A horizontal strip of CPU, memory, GPU, network and drive tiles",
  defaultSize: MIN_SIZE,
  minSize: MIN_SIZE,
  liveMinSize,
  defaultSettings: { tiles: null },
  order: 100,
  Body: FullBody,
  SettingsEditor: FullSettingsEditor,
  // 17-8: the full-strip's own tile picker affordances - a real `Tile` at full size, every
  // static/drive id offered (not percent-restricted), the chart-scale control shown.
  tilePicker: {
    Preview: FULL_STRIP_TILE_PREVIEW,
    percentTilesOnly: false,
    chartScaleApplies: true,
    // 19-6: the preview box's width must be at least `TILE_MIN_WIDTH` (`.au-widget-tile--full`'s
    // own `min-width`) or the real `Tile` it renders overflows the box. Height 36px is unchanged
    // from 17-8 - a stacked full tile only fits below its `@container` 68px threshold by switching
    // to the side-by-side layout (`tiles.css`), which this height already sits well under.
    previewSize: { width: TILE_MIN_WIDTH, height: 36 },
  },
};
