/**
 * Default column-width measurement for `DataTable` (14-5). TanStack Table
 * v9 has no built-in content-fit sizing - any column with no explicit
 * `columnDef.size` resolves to a flat 150px (see the TanStack Table entry in
 * `.claude/memories/repo/library-gotchas.md`) regardless of how short/long
 * its header or content actually is. Every function here is pure and
 * side-effect free (besides the cached canvas context used for real text
 * measurement) so it is directly unit-testable without mounting `DataTable`.
 *
 * `DataTable.tsx` is the only intended caller of the orchestrating
 * functions (`computeAutoColumnSizes`, `applyAutoColumnSizes`, the
 * signature helpers) - everything here is duck-typed against a minimal
 * `AutoWidthColumnDef` shape rather than TanStack's column-def generics so
 * this file has no dependency on `@tanstack/react-table` at all.
 */

/** Lower bound for a computed column width, in px - never let auto-sizing collapse a column unreadably narrow. */
export const AUTO_WIDTH_MIN = 60;
/**
 * Upper bound for a computed column width, in px - never let one pathological value (a long
 * path/URL) blow out the whole table layout. Revisited for 19-4: fixing the whole-row-accessor
 * measurement gap (see `stringifyColumnValue` and `sampleRenderedCellText` below) makes many more
 * columns size from real content than before, but the cap itself is orthogonal to WHERE the
 * measured text comes from - it exists so any single column (accessor-derived or DOM-derived)
 * can't push the rest of the table off screen, and 400px already comfortably fits this app's real
 * content columns (hostnames, formatted rates, byte totals, rule-condition summaries) once they
 * measure correctly. Left unchanged rather than made proportional to table width: that would need
 * the table's own measured width fed back into sizing, which is exactly the measure-render-measure
 * shape this module has to avoid. A column that still needs more room than 400px can set its own
 * `maxSize` (already supported, just unused by every consumer today).
 */
export const AUTO_WIDTH_MAX = 400;
/**
 * Horizontal chrome added around measured text before clamping: the header/cell padding
 * (12px each side) plus slack for the sort caret/resize handle that sit next to a header's text.
 */
export const AUTO_WIDTH_PADDING = 32;
/**
 * Bounded sample size per column (Decision 2, 14-5) - large enough to be representative, small
 * enough to stay cheap regardless of table size (process/install/alert tables can run to
 * thousands of rows, which is exactly why this component pairs with `@tanstack/react-virtual` in
 * the first place - a measurement pass must not scale with row count).
 */
export const AUTO_WIDTH_SAMPLE_SIZE = 64;

export type MeasureText = (text: string) => number;

/** Minimal structural shape this module needs from a column def - duck-typed against every `DataTableColumn` union member's shared fields. */
export interface AutoWidthColumnDef<TRow> {
  id?: string;
  header?: unknown;
  size?: number;
  minSize?: number;
  maxSize?: number;
  accessorFn?: (row: TRow, index: number) => unknown;
  // TanStack's real `accessorKey` type is `(string & {}) | keyof TData` (any property key of the
  // row, not just `string`) - `PropertyKey` here keeps every `DataTableColumn` union member
  // structurally assignable to this duck-typed shape without a cast at the `DataTable.tsx` call
  // site.
  accessorKey?: PropertyKey;
}

export interface ColumnWidthMeasurers {
  header: MeasureText;
  cell: MeasureText;
}

// ---------------------------------------------------------------------------
// Column identity / accessor resolution
// ---------------------------------------------------------------------------

/**
 * Mirrors TanStack's own column id resolution (explicit id, then accessorKey, then header
 * string - see the installed package's `Column_CoreProperties.id` doc comment) closely enough to
 * key a sizing map by the same identity `DataTable` ultimately applies `size` against. Falls
 * back to a position-based key only for the rare column with neither an id/key nor a string
 * header (e.g. a JSX header) - still stable across renders since consumers define columns in a
 * fixed order.
 */
export function resolveColumnId<TRow>(column: AutoWidthColumnDef<TRow>, index: number): string {
  if (typeof column.id === "string" && column.id.length > 0) return column.id;
  if (column.accessorKey !== undefined) return String(column.accessorKey);
  if (typeof column.header === "string") return column.header;
  return `__autoWidthColumn_${index}`;
}

/**
 * Resolves a raw-value accessor for a column, working for both accessor forms `columnHelper`
 * produces: a function accessor (accessorFn, used by every real `DataTable` consumer) and a
 * string-key accessor (accessorKey, used by this component's own test/story). Display/group
 * columns have neither and return null - they size from their header label alone.
 */
export function resolveAccessorFn<TRow>(
  column: AutoWidthColumnDef<TRow>,
): ((row: TRow, index: number) => unknown) | null {
  if (typeof column.accessorFn === "function") return column.accessorFn;
  if (column.accessorKey !== undefined) {
    const key = column.accessorKey;
    return (row: TRow) => (row as Record<PropertyKey, unknown>)[key];
  }
  return null;
}

/**
 * Stringifies a resolved accessor value for the FIRST measurement pass (before any row has ever
 * painted - see `computeAutoColumnSizes`). Plain objects (not Date) deliberately measure as empty
 * here: `String(row)` would just measure the useless literal "[object Object]" on every row, so a
 * whole-row accessor sizes from its header label alone for this pass.
 *
 * That is fine for genuine Actions-style columns, but 14-5 wrongly assumed it described every
 * whole-row-accessor column - in practice this codebase's dominant pattern is "return the whole
 * row, render real content plus formatting in a custom JSX `cell`" (Host, Up/Down rates, Remote
 * host, Total bytes, "Fires when", etc. - see the 19-4 plan item). This function is never made to
 * understand that JSX; instead `sampleRenderedCellText`/`computeDomRefinedColumnSizes` below run a
 * SECOND pass once real cells have painted, reading each cell's actual rendered text regardless of
 * accessor shape, and `DataTable.tsx` widens (never narrows) the first pass's result with it.
 */
export function stringifyColumnValue(value: unknown): string {
  if (value === null || value === undefined) return "";
  if (typeof value === "string") return value;
  if (typeof value === "number" || typeof value === "boolean" || typeof value === "bigint") {
    return String(value);
  }
  if (value instanceof Date) return value.toLocaleString();
  return "";
}

/**
 * Samples a bounded, deterministic slice of a column's raw values across `data` - the first half
 * of the budget (most representative of naturally-ordered data) plus an even stride through the
 * remainder (so a long tail of outliers, e.g. a very long path late in an alphabetised list,
 * still has a chance to influence the width). Never touches every row.
 */
export function sampleColumnValues<TRow>(
  data: readonly TRow[],
  accessorFn: (row: TRow, index: number) => unknown,
  sampleSize: number = AUTO_WIDTH_SAMPLE_SIZE,
): string[] {
  if (data.length === 0) return [];
  if (data.length <= sampleSize) {
    return data.map((row, index) => stringifyColumnValue(accessorFn(row, index)));
  }

  const headCount = Math.ceil(sampleSize / 2);
  const strideCount = sampleSize - headCount;
  const values: string[] = [];
  for (let index = 0; index < headCount; index++) {
    values.push(stringifyColumnValue(accessorFn(data[index], index)));
  }
  const remaining = data.length - headCount;
  const stride = Math.max(1, Math.floor(remaining / strideCount));
  for (let i = 0, index = headCount; i < strideCount && index < data.length; i++, index += stride) {
    values.push(stringifyColumnValue(accessorFn(data[index], index)));
  }
  return values;
}

// ---------------------------------------------------------------------------
// Text measurement (Decision 1, 14-5)
// ---------------------------------------------------------------------------

const FALLBACK_CHAR_WIDTH_RATIO = 0.6;

let cachedCanvasContext: CanvasRenderingContext2D | null | undefined;

/**
 * jsdom (this repo's Vitest environment) never implements the 2D canvas context - it doesn't
 * even define the CanvasRenderingContext2D global - so this checks for that global BEFORE ever
 * calling getContext("2d"), which would otherwise print a "Not implemented" warning to the
 * console from every test file that renders a DataTable. Real browsers and the Tauri webview
 * this app ships in always define this global.
 */
export function isCanvasTextMeasurementSupported(): boolean {
  return (
    typeof window !== "undefined" &&
    typeof (window as unknown as { CanvasRenderingContext2D?: unknown })
      .CanvasRenderingContext2D === "function"
  );
}

function getSharedCanvasContext(): CanvasRenderingContext2D | null {
  if (!isCanvasTextMeasurementSupported()) return null;
  if (cachedCanvasContext === undefined) {
    cachedCanvasContext = document.createElement("canvas").getContext("2d");
  }
  return cachedCanvasContext;
}

function extractFontSizePx(font: string): number {
  const match = /(\d+(?:\.\d+)?)px/.exec(font);
  return match ? Number(match[1]) : 13;
}

/**
 * Builds a text-width function for one resolved CSS font shorthand, via canvas measureText -
 * chosen (Decision 1, 14-5) over a hidden DOM span because it needs no layout/reflow per
 * candidate string, the standard technique for bulk text-width measurement. Falls back to a
 * fixed average-glyph-width heuristic derived from the font's pixel size ONLY when the canvas 2D
 * context isn't available at all (jsdom in this repo's tests, per
 * isCanvasTextMeasurementSupported above) - never in a real browser/webview, where canvas
 * measurement is always used.
 */
export function createTextMeasurer(font: string): MeasureText {
  const ctx = getSharedCanvasContext();
  if (ctx) {
    // The canvas context is a single shared instance (module-level cache, not one per measurer),
    // so font is set on every call rather than once at creation - otherwise a second measurer
    // built for a different font (header vs. cell, per DataTable.tsx) would silently repoint
    // the first measurer's later calls at the wrong font.
    return (text: string) => {
      ctx.font = font;
      return ctx.measureText(text).width;
    };
  }
  const fallbackCharWidth = extractFontSizePx(font) * FALLBACK_CHAR_WIDTH_RATIO;
  return (text: string) => text.length * fallbackCharWidth;
}

/** Reads the live, resolved CSS font shorthand from a mounted element - read once and cached by the caller (Decision 1, 14-5), not on every render. */
export function resolveElementFont(element: Element): string {
  const style = window.getComputedStyle(element);
  if (style.font) return style.font;
  return `${style.fontStyle} ${style.fontWeight} ${style.fontSize} ${style.fontFamily}`.trim();
}

// ---------------------------------------------------------------------------
// Per-column width computation
// ---------------------------------------------------------------------------

export interface ColumnAutoWidthInput {
  /** Header label to measure, already toUpperCase()'d by the caller if the header renders with text-transform: uppercase (this component's headers do). null for a non-string (JSX) header. */
  header: string | null;
  sampleValues: readonly string[];
  minSize?: number;
  maxSize?: number;
}

/**
 * Computes one column's default width from its header label plus its sampled content values,
 * clamped to minSize/maxSize if the column already set them (backward compatible with any caller
 * that does) or to the component-level AUTO_WIDTH_MIN/AUTO_WIDTH_MAX defaults otherwise
 * (Decision 3, 14-5).
 */
export function computeColumnAutoWidth(
  input: ColumnAutoWidthInput,
  measureHeader: MeasureText,
  measureCell: MeasureText,
): number {
  const headerWidth = input.header ? measureHeader(input.header) : 0;
  let contentWidth = 0;
  for (const value of input.sampleValues) {
    if (value.length === 0) continue;
    const width = measureCell(value);
    if (width > contentWidth) contentWidth = width;
  }
  const rawWidth = Math.ceil(Math.max(headerWidth, contentWidth) + AUTO_WIDTH_PADDING);
  return clampColumnWidth(rawWidth, input.minSize, input.maxSize);
}

/** Clamps a raw measured width to a column's own minSize/maxSize if set, else the component-level defaults (Decision 3, 14-5) - shared by every measurement path (text-based and rendered-geometry-based) so both clamp identically. */
function clampColumnWidth(rawWidth: number, minSize?: number, maxSize?: number): number {
  const min = minSize ?? AUTO_WIDTH_MIN;
  const max = maxSize ?? AUTO_WIDTH_MAX;
  return Math.min(Math.max(rawWidth, min), max);
}

/**
 * Computes a default size per column that has no explicit columnDef.size already (an explicit
 * size is always a hard override this never touches). Returns a plain Record<id, number>, not
 * mutated columns, so this stays a pure function of its inputs.
 */
export function computeAutoColumnSizes<TRow>(
  columns: readonly AutoWidthColumnDef<TRow>[],
  data: readonly TRow[],
  measurers: ColumnWidthMeasurers,
  sampleSize: number = AUTO_WIDTH_SAMPLE_SIZE,
): Record<string, number> {
  const sizes: Record<string, number> = {};
  columns.forEach((column, index) => {
    if (column.size !== undefined) return;
    const id = resolveColumnId(column, index);
    const header = typeof column.header === "string" ? column.header.toUpperCase() : null;
    const accessorFn = resolveAccessorFn(column);
    const sampleValues = accessorFn ? sampleColumnValues(data, accessorFn, sampleSize) : [];
    sizes[id] = computeColumnAutoWidth(
      { header, sampleValues, minSize: column.minSize, maxSize: column.maxSize },
      measurers.header,
      measurers.cell,
    );
  });
  return sizes;
}

/**
 * Merges a computed sizes map back onto the live columns array, preserving every column's
 * identity/closures untouched (only adding size to columns that don't already have one) - the
 * merge itself is O(columns) with no measurement, so it's cheap enough to run on every render
 * even though autoSizeById (the expensive part) is memoised separately (Decision 4, 14-5).
 */
export function applyAutoColumnSizes<TRow, TColumn extends AutoWidthColumnDef<TRow>>(
  columns: readonly TColumn[],
  autoSizeById: Record<string, number>,
): TColumn[] {
  return columns.map((column, index) => {
    if (column.size !== undefined) return column;
    const size = autoSizeById[resolveColumnId(column, index)];
    return size === undefined ? column : { ...column, size };
  });
}

// ---------------------------------------------------------------------------
// Memoisation signatures (Decision 4, 14-5)
// ---------------------------------------------------------------------------

/**
 * Cheap structural signature of columns' shape (id, header label, explicit size bounds) - a
 * change here means columns were genuinely added/removed/relabelled/resized-by-default, not
 * merely recreated with a fresh array identity (a proven pattern in this codebase - see the
 * TimeSeries seriesKey precedent in library-gotchas.md).
 */
export function computeColumnsSignature<TRow>(
  columns: readonly AutoWidthColumnDef<TRow>[],
): string {
  return columns
    .map((column, index) => {
      const id = resolveColumnId(column, index);
      const header = typeof column.header === "string" ? column.header : "";
      return `${id}:${header}:${column.size ?? ""}:${column.minSize ?? ""}:${column.maxSize ?? ""}`;
    })
    .join("|");
}

/**
 * Cheap structural signature of data's content, WITHOUT touching every row - data.length plus a
 * fixed 3-row anchor sample (first/middle/last) stringified through each column's accessor.
 * Bounded regardless of table size, unlike the full measurement sample, so it's safe to recompute
 * every render purely to decide whether the (expensive, canvas-measuring) sizing pass needs to
 * rerun at all.
 */
export function computeDataSignature<TRow>(
  data: readonly TRow[],
  columns: readonly AutoWidthColumnDef<TRow>[],
): string {
  if (data.length === 0) return "0";
  const accessors = columns.map(resolveAccessorFn);
  const anchors = Array.from(new Set([0, Math.floor(data.length / 2), data.length - 1]));
  const parts: string[] = [String(data.length)];
  for (const index of anchors) {
    const row = data[index];
    for (const accessorFn of accessors) {
      parts.push(accessorFn ? stringifyColumnValue(accessorFn(row, index)) : "");
    }
  }
  return parts.join("|");
}

// ---------------------------------------------------------------------------
// DOM-refined measurement (19-4, second pass)
// ---------------------------------------------------------------------------

/**
 * Reads a bounded sample of one column's ACTUALLY RENDERED cell text out of live DOM, keyed by the
 * `data-column-id` attribute `DataTable.tsx` puts on every body cell (set to TanStack's own
 * `cell.column.id`, which `resolveColumnId` above is written to match). This is what makes the
 * measurement uniform across every accessor shape - a whole-row accessor with a custom `cell` that
 * renders formatted JSX produces exactly the same kind of plain-text node as a simple string
 * accessor, so there is nothing column-shape-specific here at all.
 *
 * Deliberately reads `textContent`, never a bounding box/`offsetWidth`/`getBoundingClientRect` -
 * jsdom (this repo's Vitest environment) performs no layout at all, so anything reading rendered
 * geometry would silently measure zero in tests; `textContent` is plain DOM tree data jsdom
 * supports fully, and it is also the only DOM-derived input that plugs into this module's existing
 * canvas-measureText pipeline (`computeColumnAutoWidth` below) unchanged.
 *
 * `container.querySelectorAll` is bounded here by construction, not by trimming a large list down:
 * `DataTable` virtualizes rows, so at any moment the DOM holds only the visible window plus
 * overscan (a small, roughly constant number regardless of table size) - never the full dataset.
 * `sampleSize` is still applied as a defensive cap so this can never scale with row count even if
 * a future caller renders unvirtualized rows.
 */
export function sampleRenderedCellText(
  container: Element,
  columnId: string,
  sampleSize: number = AUTO_WIDTH_SAMPLE_SIZE,
): string[] {
  const cells = container.querySelectorAll<HTMLElement>(".au-data-table__td");
  const values: string[] = [];
  for (const cell of cells) {
    if (cell.dataset.columnId !== columnId) continue;
    const text = cell.textContent ?? "";
    if (text.length > 0) values.push(text);
    if (values.length >= sampleSize) break;
  }
  return values;
}

/**
 * Reads each rendered cell's ACTUAL LAID-OUT content width, in px, for one column - `scrollWidth`
 * of the `.au-data-table__td-content` wrapper `DataTable.tsx` places inside every body cell
 * (`data-column-id` mirrors `sampleRenderedCellText` above, same identity contract). Unlike that
 * function (`textContent` run through canvas `measureText`), this captures chrome concatenated
 * text can never see at all - a button group's own padding/border and its `gap` (20-14: multi-button
 * action columns like AlertsList's/RulesSection's undersized exactly this way, since
 * `AUTO_WIDTH_PADDING` only accounts for the cell's OWN padding, not a child button group's).
 *
 * The wrapper is `display: inline-flex; flex-shrink: 0` (dataTable.css) specifically so it never
 * gets compressed down to its own (`overflow: hidden`) td's current width before this reads it -
 * without that, a `flex-wrap: wrap` button row would reflow onto multiple lines inside a
 * still-too-narrow column instead of reporting the width it would need on one line, and this
 * function would just read back the same too-narrow number that caused the problem.
 *
 * jsdom performs no real layout at all (this module's canvas-measureText path above exists for
 * exactly that reason), so `scrollWidth` is always `0` there regardless of markup/CSS - every real
 * browser/the Tauri webview this app ships in always resolves it. A `0` reading is therefore
 * treated as "nothing usable to measure" (skipped), never as "this column needs 0px" - the same
 * convention `sampleRenderedCellText` uses for empty `textContent`.
 */
export function sampleRenderedCellWidths(
  container: Element,
  columnId: string,
  sampleSize: number = AUTO_WIDTH_SAMPLE_SIZE,
): number[] {
  const wrappers = container.querySelectorAll<HTMLElement>(".au-data-table__td-content");
  const widths: number[] = [];
  for (const wrapper of wrappers) {
    if (wrapper.dataset.columnId !== columnId) continue;
    if (wrapper.scrollWidth > 0) widths.push(wrapper.scrollWidth);
    if (widths.length >= sampleSize) break;
  }
  return widths;
}

/**
 * Second-pass column sizing (19-4, extended 20-14): re-measures every non-explicitly-sized column
 * from its actually-rendered cell content rather than the raw accessor value, so the "whole-row
 * accessor plus custom JSX cell" pattern (`stringifyColumnValue`'s documented gap) sizes from real
 * content instead of its header alone. Two independent signals are combined per column, wider wins:
 * `sampleRenderedCellText` (`textContent` through canvas `measureText`, the 19-4 pass) and
 * `sampleRenderedCellWidths` (real laid-out `scrollWidth`, the 20-14 pass) - the latter is what
 * catches a multi-button action column's padding/border/gap, chrome no text measurement can see.
 *
 * `columns` here MUST be the original column defs passed to `DataTable`, not the pass-1-sized
 * `columnsWithAutoSize` - that array has `size` set on every auto-sized column by
 * `applyAutoColumnSizes`, which would make the `column.size !== undefined` guard below (correctly)
 * skip a column a consumer genuinely sized explicitly, but (incorrectly) also skip every column
 * this module itself just sized in pass 1.
 *
 * `previousSizes` (pass 1's `autoSizeById`) is merged in via `Math.max`, never replaced - a column
 * never SHRINKS between passes in the same commit. This is not just a UX nicety, it is what keeps
 * this pass from being able to feed back into itself: neither signal reads a column's CURRENT
 * pixel width to decide its next one - `textContent` never depends on width at all, and
 * `scrollWidth` only doesn't because the wrapper it's read from is `flex-shrink: 0` (dataTable.css)
 * specifically so it resists being compressed to the column's current (possibly too-narrow) width
 * before this runs - but always taking the max is a second, independent guarantee against a
 * rendered-then-reflowed value ever being read as narrower than what already committed.
 */
export function computeDomRefinedColumnSizes<TRow>(
  columns: readonly AutoWidthColumnDef<TRow>[],
  container: Element,
  measurers: ColumnWidthMeasurers,
  previousSizes: Record<string, number>,
  sampleSize: number = AUTO_WIDTH_SAMPLE_SIZE,
): Record<string, number> {
  const sizes: Record<string, number> = {};
  columns.forEach((column, index) => {
    if (column.size !== undefined) return;
    const id = resolveColumnId(column, index);
    const header = typeof column.header === "string" ? column.header.toUpperCase() : null;
    const sampleValues = sampleRenderedCellText(container, id, sampleSize);
    const textWidth = computeColumnAutoWidth(
      { header, sampleValues, minSize: column.minSize, maxSize: column.maxSize },
      measurers.header,
      measurers.cell,
    );
    const renderedWidths = sampleRenderedCellWidths(container, id, sampleSize);
    const maxRenderedWidth = renderedWidths.length > 0 ? Math.max(...renderedWidths) : 0;
    const geometryWidth =
      maxRenderedWidth > 0
        ? clampColumnWidth(
            Math.ceil(maxRenderedWidth + AUTO_WIDTH_PADDING),
            column.minSize,
            column.maxSize,
          )
        : 0;
    const domWidth = Math.max(textWidth, geometryWidth);
    const previous = previousSizes[id];
    sizes[id] = previous === undefined ? domWidth : Math.max(previous, domWidth);
  });
  return sizes;
}
