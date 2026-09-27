/**
 * Each full tile's `min-width` in a 4px-gap flex row (`shared/tiles.css`) - raised from 72px by
 * 17-7 (Decision 1: skinny charts) for legibility; keep this in sync with `.au-widget-tile--full`'s
 * `min-width` there.
 *
 * Lives in its own module rather than `index.ts` so `FullSettingsEditor.tsx` (which needs it for
 * `tilePicker.previewSize`, 19-6) can import it too without an import cycle - `index.ts` imports
 * `FullSettingsEditor`, so the reverse import would be circular.
 */
export const TILE_MIN_WIDTH = 88;
