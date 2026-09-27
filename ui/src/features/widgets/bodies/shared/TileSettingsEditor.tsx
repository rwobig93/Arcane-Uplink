import { useId, useState, type DragEvent } from "react";

import { Disclosure } from "../../../../design/components/Disclosure";
import { exampleSnapshotForTile } from "../../lib/exampleSnapshot";
import {
  availableTileIds,
  buildTiles,
  isPercentTileId,
  resolveChartScale,
  resolveTileIds,
  tileLabel,
  type TileWidgetSettings,
} from "../../lib/tiles";
import type { TilePickerCapability, WidgetSettingsEditorProps } from "../../registry/types";
import "./tiles.css";

export interface TileSettingsEditorProps extends WidgetSettingsEditorProps, TilePickerCapability {
  defaultTileIds: readonly string[];
  includeDisks: boolean;
}

/**
 * Shared per-widget tile picker (plan 6-14 step 3, reworked by 14-16 into a collapsed-by-default,
 * draggable picker; 17-8 replaced its own live feed subscription with the split below), rendered
 * by `WidgetListSection` for every tile-based type.
 *
 * Two data sources, deliberately kept separate (17-8 Defect 1):
 * - `driveSnapshot` (a prop - see `WidgetSettingsEditorProps`'s doc) drives the OPTION list:
 *   which drives currently exist (`availableTileIds`) and their labels (`tileLabel`). A drive
 *   already selected but no longer reported stays listed (by its stored id) so it can still be
 *   removed. It comes from a single `useWidgetFeed()` call on the Widgets page, not from a
 *   subscription this component opens itself - the original defect was every one of N widgets'
 *   editors independently subscribing and replaying, kept alive even while collapsed.
 * - `exampleSnapshotForTile` (a static, hand-authored fixture resolved per tile id -
 *   `lib/exampleSnapshot.ts`, 17-13) drives every tile's PREVIEW value. A config-time thumbnail
 *   doesn't need to track live data, so this component makes zero IPC calls of its own.
 *
 * `Preview`/`percentTilesOnly`/`chartScaleApplies` (`TilePickerCapability`) are the type's own
 * settings-editor affordances (17-8 Defects 2/3) - declared once per type and threaded through by
 * that type's `*SettingsEditor` wrapper, so this shared component never branches on `widget.kind`.
 *
 * Saved as `{ tiles: string[], chartScale? }` via `widgets_set_settings` (`TileWidgetSettings`).
 */
export function TileSettingsEditor({
  widget,
  onChange,
  defaultTileIds,
  includeDisks,
  driveSnapshot,
  Preview,
  percentTilesOnly,
  chartScaleApplies,
  previewSize,
}: TileSettingsEditorProps) {
  const selected = resolveTileIds(defaultTileIds, widget.settings, driveSnapshot, includeDisks);
  const chartScale = resolveChartScale(widget.settings);
  const known = availableTileIds(driveSnapshot).filter(
    (id) => !percentTilesOnly || isPercentTileId(id),
  );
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
        {chartScaleApplies && (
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
        )}
        <ul className="au-widget-tile-editor__list au-widget-tile-editor__list--selected">
          {selected.map((id, index) => {
            const label = tileLabel(id, driveSnapshot);
            const tileValue = buildTiles(exampleSnapshotForTile(id), [id])[0] ?? null;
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
                <div
                  className="au-widget-tile-editor__preview"
                  aria-hidden="true"
                  // Sized per the TYPE's own `tilePicker.previewSize` (19-6), not a single fixed
                  // box shared by every type - see that capability's doc comment.
                  style={{ width: previewSize.width, height: previewSize.height }}
                >
                  {tileValue ? (
                    <Preview tile={tileValue} chartScale={chartScale} />
                  ) : (
                    <div className="au-widget-tile-editor__preview-placeholder">
                      {`${label} (not detected)`}
                    </div>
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
              const label = tileLabel(id, driveSnapshot);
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
