import { useRef } from "react";
import {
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
import "./dataTable.css";

/**
 * Fixed feature set shared by every `DataTable` instance (row sorting +
 * column sizing, for now - extend here if a future consumer needs
 * filtering/grouping/selection; every `DataTable` column helper must be
 * created via `createDataTableColumnHelper` so column types line up with
 * this set).
 */
export const dataTableFeatures = {
  rowSortingFeature,
  columnSizingFeature,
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

  const table = useTable(
    {
      features: dataTableFeatures,
      columns,
      data,
      getRowId: getRowId as ((row: TData) => string) | undefined,
      initialState: initialSorting ? { sorting: initialSorting } : undefined,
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
      <table className="au-data-table__table" style={{ display: "grid" }}>
        <thead
          className="au-data-table__head"
          style={{ display: "grid", position: "sticky", top: 0, zIndex: 1 }}
        >
          {table.getHeaderGroups().map((headerGroup) => (
            <tr key={headerGroup.id} style={{ display: "flex", width: "100%" }}>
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
                  width: "100%",
                  transform: `translateY(${virtualRow.start}px)`,
                  height: rowHeight,
                }}
              >
                {row.getAllCells().map((cell) => (
                  <td
                    key={cell.id}
                    className="au-data-table__td"
                    style={{ display: "flex", alignItems: "center", width: cell.column.getSize() }}
                  >
                    <table.FlexRender cell={cell} />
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
