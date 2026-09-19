import { useWidgetFeed } from "../../hooks/useWidgetFeed";
import {
  availableTileIds,
  resolveTileIds,
  tileLabel,
  type TileWidgetSettings,
} from "../../lib/tiles";
import type { WidgetSettingsEditorProps } from "../../registry/types";
import "./tiles.css";

export interface TileSettingsEditorProps extends WidgetSettingsEditorProps {
  defaultTileIds: readonly string[];
  includeDisks: boolean;
}

/**
 * Shared per-widget tile picker (plan 6-14 step 3), rendered by `WidgetListSection` for every
 * tile-based type. Reads the live feed itself (the settings editor lives on the Widgets page,
 * not inside a widget window) so drives currently plugged in show up as options; a drive already
 * selected but no longer reported stays listed (by its stored id) so it can still be removed.
 * Saved as `{ tiles: string[] }` via `widgets_set_settings`.
 */
export function TileSettingsEditor({
  widget,
  onChange,
  defaultTileIds,
  includeDisks,
}: TileSettingsEditorProps) {
  const feed = useWidgetFeed();
  const snapshot = feed.snapshot;
  const selected = resolveTileIds(defaultTileIds, widget.settings, snapshot, includeDisks);
  const known = availableTileIds(snapshot);
  // Selected tiles first, in their configured order (so the move buttons reorder visually
  // adjacent rows), then every other tile available to add.
  const catalog = [...selected, ...known.filter((id) => !selected.includes(id))];

  const save = (tiles: string[]) => onChange({ tiles } satisfies TileWidgetSettings);

  const toggle = (id: string) => {
    save(selected.includes(id) ? selected.filter((t) => t !== id) : [...selected, id]);
  };

  const move = (id: string, delta: number) => {
    const index = selected.indexOf(id);
    const target = index + delta;
    if (index < 0 || target < 0 || target >= selected.length) return;
    const next = [...selected];
    [next[index], next[target]] = [next[target], next[index]];
    save(next);
  };

  return (
    <fieldset className="au-widget-tile-editor">
      <legend>Tiles</legend>
      <ul className="au-widget-tile-editor__list">
        {catalog.map((id) => {
          const index = selected.indexOf(id);
          const checked = index !== -1;
          const label = tileLabel(id, snapshot);
          return (
            <li key={id} className="au-widget-tile-editor__row">
              <label>
                <input type="checkbox" checked={checked} onChange={() => toggle(id)} />
                {label}
              </label>
              <button
                type="button"
                disabled={!checked || index === 0}
                onClick={() => move(id, -1)}
                aria-label={`Move ${label} up`}
              >
                ↑
              </button>
              <button
                type="button"
                disabled={!checked || index === selected.length - 1}
                onClick={() => move(id, 1)}
                aria-label={`Move ${label} down`}
              >
                ↓
              </button>
            </li>
          );
        })}
      </ul>
    </fieldset>
  );
}
