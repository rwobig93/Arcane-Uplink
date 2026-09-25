import type { WidgetTypeDefinition } from "../../registry/types";
import { COMPACT_DEFAULT_TILE_IDS, resolveTileIds } from "../../lib/tiles";
import { CompactHorizontalBody } from "./CompactHorizontalBody";
import { CompactHorizontalSettingsEditor } from "./CompactHorizontalSettingsEditor";

/** Each compact tile's `min-width` in a 4px-gap flex row (`shared/tiles.css`). */
const TILE_MIN_WIDTH = 52;
const TILE_GAP = 4;
/** Same fixed chrome as the full-strip kind - see `bodies/full/index.ts`. */
const CHROME_WIDTH = 16;

/**
 * Generalises the original derivation (`4 * 52 + 3 * 4 = 220px`, "well
 * inside the existing 320px default") into a function of the widget's
 * ACTUAL configured tile count. That default-set assumption does not bound
 * what a user can pick: `TileSettingsEditor`'s catalog is every static tile
 * plus every currently reported drive (`availableTileIds`), regardless of
 * this kind's `includeDisks={false}` (that flag only affects the *default*
 * set, not the picker's options) - so this kind is exposed to the same
 * tile-count growth gap as `full`, just without drives contributing to the
 * untouched default. Re-verified per item 14-18's step 1.
 */
export function minWidthForTileCount(count: number): number {
  const tiles = Math.max(count, 0);
  return tiles * TILE_MIN_WIDTH + Math.max(tiles - 1, 0) * TILE_GAP + CHROME_WIDTH;
}

const MIN_SIZE = { width: 320, height: 64 };

/** See `bodies/full/index.ts`'s `liveMinSize` for the general shape; this
 * kind never auto-includes drives (`includeDisks: false`), so `snapshot`
 * being `null` never under-counts even the untouched-default case. */
function liveMinSize(settings: unknown): { width: number; height: number } {
  const count = resolveTileIds(COMPACT_DEFAULT_TILE_IDS, settings, null, false).length;
  return { width: minWidthForTileCount(count), height: MIN_SIZE.height };
}

export const widgetType: WidgetTypeDefinition = {
  kind: "compact-horizontal",
  label: "Compact (horizontal)",
  description: "A single row of key values with tiny sparklines",
  defaultSize: MIN_SIZE,
  minSize: MIN_SIZE,
  liveMinSize,
  defaultSettings: { tiles: null },
  order: 110,
  Body: CompactHorizontalBody,
  SettingsEditor: CompactHorizontalSettingsEditor,
};
