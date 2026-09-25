import { useId, useState, type DragEvent } from "react";

import { Disclosure } from "../../../../design/components/Disclosure";
import { useWidgetFeed } from "../../hooks/useWidgetFeed";
import {
  availableTileIds,
  buildTiles,
  resolveChartScale,
  resolveTileIds,
  tileLabel,
  type TileWidgetSettings,
} from "../../lib/tiles";
import type { WidgetSettingsEditorProps } from "../../registry/types";
import { Tile } from "./Tile";
import "./tiles.css";

export interface TileSettingsEditorProps extends WidgetSettingsEditorProps {
  defaultTileIds: readonly string[];
  includeDisks: boolean;
}

/**
 * Shared per-widget tile picker (plan 6-14 step 3, reworked by 14-16 into a collapsed-by-default,
 * draggable picker), rendered by `WidgetListSection` for every tile-based type. Reads the live
 * feed itself (the settings editor lives on the Widgets page, not inside a widget window) so
 * drives currently plugged in show up as options; a drive already selected but no longer reported
 * stays listed (by its stored id) so it can still be removed.
 * Saved as `{ tiles: string[], chartScale? }` via `widgets_set_settings` (`TileWidgetSettings`).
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
  const chartScale = resolveChartScale(widget.settings);
  const known = availableTileIds(snapshot);
  const addable = known.filter((id) => !selected.includes(id));

  // Collapsed by default (14-16 Decision 1) - local, unpersisted UI state; see `Disclosure`'s own
  // doc comment on callers owning persistence.
  const [open, setOpen] = useState(false);
  // Native HTML5 drag state (14-16 Decision 2) - which row is being dragged, and which row it's
  // currently hovering over (for drop-target styling). Neither is persisted; both reset on drop
  // or on a cancelled drag (`onDragEnd` always fires, even when `onDrop` doesn't).
  const [dragId, setDragId] = useState<string | null>(null);
  const [dragOverId, setDragOverId] = useState<string | null>(null);
  const chartScaleId = useId();

  const save = (updates: Partial<TileWidgetSettings>) => {
    onChange({ tiles: selected, chartScale, ...updates } satisfies TileWidgetSettings);
  };

  const toggle = (id: string) => {
    save({ tiles: selected.includes(id) ? selected.filter((t) => t !== id) : [...selected, id] });
  };

  /** Moves `id` to `targetIndex` in the selected order - shared by the up/down buttons (always a
   * ±1 target) and drag-and-drop (any target), so both write the same shape of change. */
  const moveTo = (id: string, targetIndex: number) => {
    const index = selected.indexOf(id);
    if (index < 0 || targetIndex < 0 || targetIndex >= selected.length || index === targetIndex) {
      return;
    }
    const next = [...selected];
    const [item] = next.splice(index, 1);
    next.splice(targetIndex, 0, item);
    save({ tiles: next });
  };

  const endDrag = () => {
    setDragId(null);
    setDragOverId(null);
  };

  const handleDragStart = (id: string) => (event: DragEvent<HTMLLIElement>) => {
    setDragId(id);
    event.dataTransfer.effectAllowed = "move";
    event.dataTransfer.setData("text/plain", id);
  };

  const handleDragOver = (id: string) => (event: DragEvent<HTMLLIElement>) => {
    if (dragId === null || dragId === id) return;
    event.preventDefault();
    event.dataTransfer.dropEffect = "move";
    setDragOverId(id);
  };

  const handleDrop = (id: string) => (event: DragEvent<HTMLLIElement>) => {
    event.preventDefault();
    if (dragId !== null) moveTo(dragId, selected.indexOf(id));
    endDrag();
  };

  return (
    <Disclosure title="Tiles" open={open} onToggle={setOpen} className="au-widget-tile-editor">
      <fieldset className="au-widget-tile-editor__fieldset" aria-label="Tiles">
        <div className="au-widget-tile-editor__chart-scale">
          <label htmlFor={chartScaleId}>Chart scale</label>
          <select
            id={chartScaleId}
            value={chartScale ?? "absolute"}
            onChange={(event) =>
              save({ chartScale: event.target.value === "dynamic" ? "dynamic" : "absolute" })
            }
          >
            <option value="absolute">Fixed 0-100%</option>
            <option value="dynamic">Auto-scale</option>
          </select>
        </div>
        <ul className="au-widget-tile-editor__list au-widget-tile-editor__list--selected">
          {selected.map((id, index) => {
            const label = tileLabel(id, snapshot);
            const tileValue = buildTiles(snapshot, [id])[0] ?? null;
            const rowClassName = [
              "au-widget-tile-editor__row",
              dragId === id && "au-widget-tile-editor__row--dragging",
              dragOverId === id && "au-widget-tile-editor__row--drop-target",
            ]
              .filter(Boolean)
              .join(" ");
            return (
              <li
                key={id}
                className={rowClassName}
                draggable
                onDragStart={handleDragStart(id)}
                onDragOver={handleDragOver(id)}
                onDrop={handleDrop(id)}
                onDragEnd={endDrag}
              >
                <div className="au-widget-tile-editor__preview" aria-hidden="true">
                  {tileValue ? (
                    <Tile
                      tile={tileValue}
                      ts={null}
                      size="compact"
                      seed={null}
                      chartScale={chartScale}
                    />
                  ) : (
                    <div className="au-widget-tile-editor__preview-placeholder">{label}</div>
                  )}
                </div>
                <label className="au-widget-tile-editor__checkbox-label">
                  <input type="checkbox" checked onChange={() => toggle(id)} />
                  {label}
                </label>
                <button
                  type="button"
                  disabled={index === 0}
                  onClick={() => moveTo(id, index - 1)}
                  aria-label={`Move ${label} up`}
                >
                  ↑
                </button>
                <button
                  type="button"
                  disabled={index === selected.length - 1}
                  onClick={() => moveTo(id, index + 1)}
                  aria-label={`Move ${label} down`}
                >
                  ↓
                </button>
              </li>
            );
          })}
        </ul>
        {addable.length > 0 && (
          <ul className="au-widget-tile-editor__list au-widget-tile-editor__list--addable">
            {addable.map((id) => {
              const label = tileLabel(id, snapshot);
              return (
                <li key={id} className="au-widget-tile-editor__row">
                  <label>
                    <input type="checkbox" checked={false} onChange={() => toggle(id)} />
                    {label}
                  </label>
                </li>
              );
            })}
          </ul>
        )}
      </fieldset>
    </Disclosure>
  );
}
