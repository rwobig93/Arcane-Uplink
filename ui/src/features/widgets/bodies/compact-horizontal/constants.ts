/**
 * Each compact tile's `min-width` in a 4px-gap flex row (`shared/tiles.css`) - raised from 52px by
 * 17-7 (Decision 1: skinny charts); keep this in sync with `.au-widget-tile--compact`'s `min-width`
 * there.
 *
 * Lives in its own module rather than `index.ts` so `CompactHorizontalSettingsEditor.tsx` (which
 * needs it for `tilePicker.previewSize`, 19-6) can import it too without an import cycle -
 * `index.ts` imports `CompactHorizontalSettingsEditor`, so the reverse import would be circular.
 * `compact-vertical` shares this same `--compact` CSS floor and imports this constant too, rather
 * than hand-copying the literal.
 */
export const TILE_MIN_WIDTH = 64;
