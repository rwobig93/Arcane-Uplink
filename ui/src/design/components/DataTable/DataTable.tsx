import { useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  columnResizingFeature,
  columnSizingFeature,
  createColumnHelper,
  createSortedRowModel,
  rowSortingFeature,
  sortFn_alphanumeric,
  sortFn_datetime,
  sortFn_text,
  useTable,
  type SortingState,
} from "@tanstack/react-table";
import { useVirtualizer } from "@tanstack/react-virtual";

import { EmptyState } from "../EmptyState/EmptyState";
import {
  applyAutoColumnSizes,
  computeAutoColumnSizes,
  computeColumnsSignature,
  computeDataSignature,
  computeDomRefinedColumnSizes,
  createTextMeasurer,
  resolveElementFont,
} from "./columnAutoWidth";
import "./dataTable.css";

/**
 * Fixed feature set shared by every `DataTable` instance (row sorting +
 * column sizing + drag-to-resize, for now - extend here if a future
 * consumer needs filtering/grouping/selection; every `DataTable` column
 * helper must be created via `createDataTableColumnHelper` so column types
 * line up with this set). `columnResizingFeature` is the feature that
 * actually supplies `header.getResizeHandler()`/`column.getIsResizing()` -
 * `columnSizingFeature` alone only resolves static `size`/`minSize`/`maxSize`.
 */
export const dataTableFeatures = {
  rowSortingFeature,
  columnSizingFeature,
  columnResizingFeature,
  sortedRowModel: createSortedRowModel(),
  sortFns: { alphanumeric: sortFn_alphanumeric, datetime: sortFn_datetime, text: sortFn_text },
};

// eslint-disable-next-line @typescript-eslint/no-explicit-any
type AnyRowData = Record<string, any>;

/** Typed column helper matching `DataTable`'s feature set - use this to build a table's `columns`. */
export function createDataTableColumnHelper<TData extends AnyRowData>() {
  return createColumnHelper<typeof dataTableFeatures, TData>();
}

type DataTableColumnHelper<TData extends AnyRowData> = ReturnType<
  typeof createDataTableColumnHelper<TData>
>;
export type DataTableColumn<TData extends AnyRowData> = ReturnType<
  DataTableColumnHelper<TData>["columns"]
>[number];

export interface DataTableProps<TData extends AnyRowData> {
  data: TData[];
  columns: DataTableColumn<TData>[];
  getRowId?: (row: TData) => string;
  /** Sort applied before the user interacts with a column header. */
  initialSorting?: SortingState;
  /** Fixed row height in px - required for virtualization's size estimate. */
  rowHeight?: number;
  /** Visible viewport height in px; the table scrolls internally beyond this. */
  height?: number;
  emptyMessage?: string;
}

/**
 * Virtualised data table: `@tanstack/react-table` (v9's `useTable` +
 * feature-object API) for headless table state, `@tanstack/react-virtual`
 * for windowed row rendering so large datasets (thousands of rows - e.g.
 * install/process/alert history) don't all mount at once. Row positioning
 * uses `transform: translateY()` (per the spike's animation-technique
 * rule), not a layout-triggering `top` offset.
 */
export function DataTable<TData extends AnyRowData>({
  data,
  columns,
  getRowId,
  initialSorting,
  rowHeight = 36,
  height = 420,
  emptyMessage = "No rows",
}: DataTableProps<TData>) {
  const containerRef = useRef<HTMLDivElement | null>(null);

  // Auto-width (14-5): read the header/body cell's live computed font ONCE
  // (Decision 1) from real mounted elements, cached in a ref so this never
  // re-queries the DOM once resolved. Runs as an effect with no deps array
  // because the very first render(s) can predate the table markup existing
  // at all (e.g. the empty-state branch below) - the ref guard makes every
  // post-resolution render's cost a single boolean check.
  const fontsResolvedRef = useRef(false);
  const [fonts, setFonts] = useState<{ header: string; cell: string } | null>(null);
  // Intentionally no deps array - the empty-state branch below means the
  // table markup this reads may not exist on the first render(s), so this
  // has to retry on every render until it succeeds; `fontsResolvedRef` (not
  // a dep array) is what stops it from looping once resolved, and
  // `setFonts` is only ever called once (guarded by the same ref) so this
  // can't cause the update loop `react-hooks/exhaustive-deps` warns about.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  useLayoutEffect(() => {
    if (fontsResolvedRef.current) return;
    const container = containerRef.current;
    if (!container) return;
    const headerEl = container.querySelector<HTMLElement>(".au-data-table__th");
    const cellEl = container.querySelector<HTMLElement>(".au-data-table__td");
    if (!headerEl || !cellEl) return;
    fontsResolvedRef.current = true;
    setFonts({ header: resolveElementFont(headerEl), cell: resolveElementFont(cellEl) });
  });

  const measurers = useMemo(
    () =>
      fonts
        ? { header: createTextMeasurer(fonts.header), cell: createTextMeasurer(fonts.cell) }
        : null,
    [fonts],
  );

  // Cheap structural signatures (Decision 4) - recomputed every render, but
  // bounded regardless of column/row count, so this never scales with table
  // size. `autoSizeById` below - the expensive canvas-measuring pass - is
  // keyed on these strings rather than on `columns`/`data` identity, so
  // consumers that recreate those arrays every render (every real DataTable
  // consumer does) don't force a re-measure on every render.
  const columnsSignature = computeColumnsSignature(columns);
  const dataSignature = computeDataSignature(data, columns);

  const autoSizeById = useMemo(
    () => (measurers ? computeAutoColumnSizes(columns, data, measurers) : {}),
    // eslint-disable-next-line react-hooks/exhaustive-deps -- keyed on structural signatures, not columns/data identity; see the comment above.
    [columnsSignature, dataSignature, measurers],
  );

  // Auto-width, pass 2 (19-4): `autoSizeById` above sizes from the raw accessor value, which is
  // empty for the "whole row accessor + custom JSX cell" pattern nearly every real DataTable
  // consumer uses for genuine content columns (Host, Up/Down rates, "Fires when", ...) - those
  // columns size from their header alone after pass 1. Once real cells have painted, this refines
  // them from what actually rendered, uniformly, regardless of accessor shape.
  //
  // Convergence: this effect is keyed by the SAME structural signature strings as `autoSizeById`
  // (not by columns/data identity, and not by anything derived from a column's own committed
  // pixel width), guarded by `domRefinementKeyRef` so it does the expensive DOM read/measure at
  // most once per distinct (columnsSignature, dataSignature) pair - a plain string-equality check
  // on every other render. It also never reads column width/layout from the DOM (only
  // `textContent`, which a column's size cannot affect), so there is no channel for a size change
  // to alter what this measures next. One extra render can follow the one `setDomRefinedSizeById`
  // call per signature change (the same shape as the font-resolution effect above); after that,
  // the guard short-circuits before touching the DOM again until data/columns genuinely change.
  const domRefinementKeyRef = useRef<string | null>(null);
  const [domRefinedSizeById, setDomRefinedSizeById] = useState<Record<string, number>>({});
  // eslint-disable-next-line react-hooks/exhaustive-deps -- retried on every render until it can succeed (mirrors the font-resolution effect above); `domRefinementKeyRef` (not a dep array) is what stops it from re-running once this signature pair is settled.
  useLayoutEffect(() => {
    if (!measurers) return;
    const key = `${columnsSignature}|${dataSignature}`;
    if (domRefinementKeyRef.current === key) return;
    const container = containerRef.current;
    if (!container) return;
    if (!container.querySelector(".au-data-table__td")) return;
    const refined = computeDomRefinedColumnSizes(columns, container, measurers, autoSizeById);
    domRefinementKeyRef.current = key;
    setDomRefinedSizeById(refined);
  });

  // DOM-refined sizes (pass 2) always win over pass 1 where present - `computeDomRefinedColumnSizes`
  // already folds pass 1's value in via `Math.max`, so this is never a regression, only a possible
  // no-op.
  const finalSizeById =
    Object.keys(domRefinedSizeById).length > 0
      ? { ...autoSizeById, ...domRefinedSizeById }
      : autoSizeById;

  // Merging the computed sizes back onto `columns` is O(columns) with no
  // measurement, so - unlike `autoSizeById` above - it's cheap enough to run
  // on every render, which is required to keep every column's live closures
  // (onClick handlers, etc. - see AlertsList/ProcessTable) fresh rather than
  // reusing a memoised-and-now-stale columns array.
  const columnsWithAutoSize = applyAutoColumnSizes<TData, DataTableColumn<TData>>(
    columns,
    finalSizeById,
  );

  const table = useTable(
    {
      features: dataTableFeatures,
      columns: columnsWithAutoSize,
      data,
      getRowId: getRowId as ((row: TData) => string) | undefined,
      initialState: initialSorting ? { sorting: initialSorting } : undefined,
      // Commit resized widths on pointer release, not per pixel of drag -
      // avoids re-rendering (and re-measuring) every virtualised row on
      // every mousemove while a column is being dragged.
      columnResizeMode: "onEnd",
    },
    (state) => state,
  );

  const { rows } = table.getRowModel();

  const rowVirtualizer = useVirtualizer({
    count: rows.length,
    estimateSize: () => rowHeight,
    getScrollElement: () => containerRef.current,
    overscan: 8,
  });

  if (rows.length === 0) {
    return (
      <div className="au-data-table au-data-table--empty" style={{ height }}>
        <EmptyState title={emptyMessage} />
      </div>
    );
  }

  return (
    <div className="au-data-table" ref={containerRef} style={{ height, overflow: "auto" }}>
      <table
        className="au-data-table__table"
        style={{ display: "grid", width: table.getTotalSize() }}
      >
        <thead
          className="au-data-table__head"
          style={{ display: "grid", position: "sticky", top: 0, zIndex: 1 }}
        >
          {table.getHeaderGroups().map((headerGroup) => (
            <tr key={headerGroup.id} style={{ display: "flex", width: table.getTotalSize() }}>
              {headerGroup.headers.map((header) => (
                <th
                  key={header.id}
                  className={
                    header.column.getCanSort()
                      ? "au-data-table__th au-data-table__th--sortable"
                      : "au-data-table__th"
                  }
                  style={{ display: "flex", alignItems: "center", width: header.getSize() }}
                  onClick={header.column.getToggleSortingHandler()}
                >
                  {header.isPlaceholder ? null : <table.FlexRender header={header} />}
                  {{ asc: " ▲", desc: " ▼" }[header.column.getIsSorted() as string] ?? null}
                  {header.column.getCanResize() ? (
                    <div
                      className={
                        header.column.getIsResizing()
                          ? "au-data-table__resizer au-data-table__resizer--resizing"
                          : "au-data-table__resizer"
                      }
                      onMouseDown={(event) => {
                        // Without this, a resize drag also toggles sort via
                        // the <th>'s onClick handler above.
                        event.stopPropagation();
                        header.getResizeHandler()(event);
                      }}
                      onTouchStart={(event) => {
                        event.stopPropagation();
                        header.getResizeHandler()(event);
                      }}
                      onClick={(event) => event.stopPropagation()}
                      onDoubleClick={(event) => {
                        // Auto-fit (20-14): clear this column's manual size override so
                        // `getSize()` falls back to `columnDef.size`, which `columnsWithAutoSize`
                        // above keeps set to the latest measured (header + rendered cells) auto
                        // width on every render - no separate re-measurement needed here.
                        event.stopPropagation();
                        header.column.resetSize();
                      }}
                    />
                  ) : null}
                </th>
              ))}
            </tr>
          ))}
        </thead>
        <tbody
          style={{ display: "grid", height: rowVirtualizer.getTotalSize(), position: "relative" }}
        >
          {rowVirtualizer.getVirtualItems().map((virtualRow) => {
            const row = rows[virtualRow.index];
            return (
              <tr
                key={row.id}
                className="au-data-table__row"
                style={{
                  display: "flex",
                  position: "absolute",
                  width: table.getTotalSize(),
                  transform: `translateY(${virtualRow.start}px)`,
                  height: rowHeight,
                }}
              >
                {row.getAllCells().map((cell) => (
                  <td
                    key={cell.id}
                    className="au-data-table__td"
                    data-column-id={cell.column.id}
                    style={{ display: "flex", alignItems: "center", width: cell.column.getSize() }}
                  >
                    {/* Measurement wrapper (20-14) - `computeDomRefinedColumnSizes` reads this
                        element's `scrollWidth` to catch chrome (button padding/border/gap) plain
                        `textContent` measurement can't see; see `dataTable.css` for why it's
                        `flex-shrink: 0`. */}
                    <span className="au-data-table__td-content" data-column-id={cell.column.id}>
                      <table.FlexRender cell={cell} />
                    </span>
                  </td>
                ))}
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}
