import { fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ThemeProvider } from "../../theme/ThemeProvider";
import { mockOffsetDimensions, restoreOffsetDimensions } from "../../../test/mockOffsetDimensions";
import * as columnAutoWidth from "./columnAutoWidth";
import { createDataTableColumnHelper, DataTable } from "./DataTable";
import dataTableCss from "./dataTable.css?raw";

// Spies on the real implementation (not a blind mock) so every other test in this file still
// gets genuinely-computed widths - only the call count is observed, for the memoisation test
// below (Decision 4, 14-5).
vi.mock("./columnAutoWidth", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./columnAutoWidth")>();
  return { ...actual, computeAutoColumnSizes: vi.fn(actual.computeAutoColumnSizes) };
});

interface HostRow {
  id: string;
  host: string;
  status: string;
}

const columnHelper = createDataTableColumnHelper<HostRow>();
const columns = [
  columnHelper.accessor("host", { header: "Host", size: 160 }),
  columnHelper.accessor("status", { header: "Status", size: 120 }),
];

const rows: HostRow[] = [
  { id: "1", host: "arcane-node-001", status: "online" },
  { id: "2", host: "arcane-node-002", status: "offline" },
];

function renderTable() {
  return render(
    <ThemeProvider>
      <DataTable data={rows} columns={columns} getRowId={(row) => row.id} />
    </ThemeProvider>,
  );
}

describe("DataTable column resizing", () => {
  beforeEach(() => {
    // jsdom reports 0 for every element's offsetWidth/offsetHeight (what
    // @tanstack/react-virtual reads), which would make the virtualizer think
    // the viewport has zero height and render no body rows at all.
    mockOffsetDimensions(420, 1000);
  });

  afterEach(() => {
    restoreOffsetDimensions();
  });

  it("renders a resize handle for a resizable column", () => {
    renderTable();
    const header = screen.getByRole("columnheader", { name: "Host" });
    expect(header.querySelector(".au-data-table__resizer")).not.toBeNull();
  });

  it("does not toggle sort when a resize drag's mousedown/click lands on the handle", () => {
    renderTable();
    const header = screen.getByRole("columnheader", { name: "Host" });
    const handle = header.querySelector(".au-data-table__resizer") as HTMLElement;

    fireEvent.mouseDown(handle, { clientX: 0 });
    fireEvent.mouseUp(document, { clientX: 40 });
    // A completed press-release on the same element also fires a browser
    // "click" afterwards - simulate that explicitly since jsdom doesn't
    // synthesize it from mousedown/mouseup on its own.
    fireEvent.click(handle);

    expect(header.textContent).not.toMatch(/[▲▼]/);
  });

  it("still toggles sort when the header body itself is clicked", () => {
    renderTable();
    const header = screen.getByRole("columnheader", { name: "Host" });

    fireEvent.click(header);

    expect(header.textContent).toMatch(/[▲▼]/);
  });

  it("commits a resized header width to its matching body cell", () => {
    renderTable();
    const header = screen.getByRole("columnheader", { name: "Host" }) as HTMLElement;
    const handle = header.querySelector(".au-data-table__resizer") as HTMLElement;
    const initialWidth = header.style.width;

    fireEvent.mouseDown(handle, { clientX: 0 });
    fireEvent.mouseUp(document, { clientX: 60 });

    const resizedWidth = header.style.width;
    expect(resizedWidth).not.toBe(initialWidth);

    const cell = document.querySelector(".au-data-table__td") as HTMLElement;
    expect(cell.style.width).toBe(resizedWidth);
  });
});

describe("DataTable auto column width", () => {
  interface AutoWidthRow {
    id: string;
    shortField: string;
    longField: string;
  }

  const autoColumnHelper = createDataTableColumnHelper<AutoWidthRow>();
  // Neither column sets an explicit `size` - the bug this item fixes is every such column
  // falling back to TanStack's flat 150px default regardless of header/content length.
  function buildAutoColumns() {
    return [
      autoColumnHelper.accessor("shortField", { id: "short", header: "ID" }),
      autoColumnHelper.accessor("longField", {
        id: "long",
        header: "A Very Long Column Header Label",
      }),
    ];
  }
  function buildAutoRows(): AutoWidthRow[] {
    return [
      { id: "1", shortField: "1", longField: "a-reasonably-long-cell-value-here" },
      { id: "2", shortField: "2", longField: "another-reasonably-long-value" },
    ];
  }

  beforeEach(() => {
    mockOffsetDimensions(420, 1000);
  });

  afterEach(() => {
    restoreOffsetDimensions();
    vi.mocked(columnAutoWidth.computeAutoColumnSizes).mockClear();
  });

  function widthOf(headerName: string): number {
    const header = screen.getByRole("columnheader", { name: headerName }) as HTMLElement;
    return Number.parseFloat(header.style.width);
  }

  it("gives a long-header column a wider computed width than a short-header column", () => {
    render(
      <ThemeProvider>
        <DataTable data={buildAutoRows()} columns={buildAutoColumns()} getRowId={(r) => r.id} />
      </ThemeProvider>,
    );

    expect(widthOf("A Very Long Column Header Label")).toBeGreaterThan(widthOf("ID"));
    // Neither column should still be sitting at TanStack's flat, content-blind 150px default.
    expect(widthOf("ID")).not.toBe(150);
  });

  it("keeps a manually resized column's width after new data arrives (auto-sizing never overrides a user resize)", () => {
    const { rerender } = render(
      <ThemeProvider>
        <DataTable data={buildAutoRows()} columns={buildAutoColumns()} getRowId={(r) => r.id} />
      </ThemeProvider>,
    );

    const header = screen.getByRole("columnheader", { name: "ID" }) as HTMLElement;
    const handle = header.querySelector(".au-data-table__resizer") as HTMLElement;
    fireEvent.mouseDown(handle, { clientX: 0 });
    fireEvent.mouseUp(document, { clientX: 200 });
    const resizedWidth = header.style.width;
    expect(resizedWidth).not.toBe("");

    const newRows: AutoWidthRow[] = [
      { id: "3", shortField: "3", longField: "a-completely-different-and-much-longer-value" },
    ];
    rerender(
      <ThemeProvider>
        <DataTable data={newRows} columns={buildAutoColumns()} getRowId={(r) => r.id} />
      </ThemeProvider>,
    );

    expect(screen.getByRole("columnheader", { name: "ID" }).style.width).toBe(resizedWidth);
  });

  it("double-click on a resizer resets a manually shrunk column back to its auto-fit width (20-14)", () => {
    render(
      <ThemeProvider>
        <DataTable data={buildAutoRows()} columns={buildAutoColumns()} getRowId={(r) => r.id} />
      </ThemeProvider>,
    );

    const autoWidth = widthOf("ID");

    const header = screen.getByRole("columnheader", { name: "ID" }) as HTMLElement;
    const handle = header.querySelector(".au-data-table__resizer") as HTMLElement;
    fireEvent.mouseDown(handle, { clientX: 300 });
    fireEvent.mouseUp(document, { clientX: 0 });
    expect(widthOf("ID")).toBeLessThan(autoWidth);

    fireEvent.doubleClick(handle);

    expect(widthOf("ID")).toBe(autoWidth);
  });

  it("does not re-run the measurement pass when columns/data are recreated with the same content (Decision 4)", () => {
    const { rerender } = render(
      <ThemeProvider>
        <DataTable data={buildAutoRows()} columns={buildAutoColumns()} getRowId={(r) => r.id} />
      </ThemeProvider>,
    );

    const callsAfterMount = vi.mocked(columnAutoWidth.computeAutoColumnSizes).mock.calls.length;
    expect(callsAfterMount).toBeGreaterThan(0);

    // Fresh array/object identities, identical content - the exact pattern every real DataTable
    // consumer uses (columns/data literals rebuilt inline on every render).
    rerender(
      <ThemeProvider>
        <DataTable data={buildAutoRows()} columns={buildAutoColumns()} getRowId={(r) => r.id} />
      </ThemeProvider>,
    );

    expect(vi.mocked(columnAutoWidth.computeAutoColumnSizes).mock.calls.length).toBe(
      callsAfterMount,
    );
  });

  it("sizes a whole-row-accessor column with a custom JSX cell from its rendered content, not just its header (19-4)", () => {
    // The bug this covers: a column built as `columnHelper.accessor((row) => row, { cell: ... })`
    // - the dominant real-world pattern (EndpointsTable's Host, HostAggregateView's Total bytes,
    // RulesSection's "Fires when", etc.) - has an empty accessor-value string (stringifyColumnValue
    // returns "" for a plain object), so pre-19-4 it sized from its header alone regardless of
    // what the custom `cell` actually rendered. Two renders with the same header but very
    // different rendered cell text must therefore differ in width to prove this is now DOM-driven.
    interface WholeRowRow {
      id: string;
      name: string;
    }
    const wholeRowHelper = createDataTableColumnHelper<WholeRowRow>();

    function renderWithCellText(cellText: string) {
      const columns = [
        wholeRowHelper.accessor((row) => row, {
          id: "custom",
          header: "Name",
          cell: () => <span>{cellText}</span>,
        }),
      ];
      const data: WholeRowRow[] = [
        { id: "1", name: "a" },
        { id: "2", name: "b" },
      ];
      return render(
        <ThemeProvider>
          <DataTable data={data} columns={columns} getRowId={(row) => row.id} />
        </ThemeProvider>,
      );
    }

    const { unmount: unmountShort } = renderWithCellText("x");
    const shortWidth = widthOf("Name");
    unmountShort();

    const { unmount: unmountLong } = renderWithCellText(
      "a much longer rendered value than the header Name could ever suggest on its own",
    );
    const longWidth = widthOf("Name");
    unmountLong();

    expect(longWidth).toBeGreaterThan(shortWidth);
  });

  it("does re-run the measurement pass when the data content genuinely changes", () => {
    const { rerender } = render(
      <ThemeProvider>
        <DataTable data={buildAutoRows()} columns={buildAutoColumns()} getRowId={(r) => r.id} />
      </ThemeProvider>,
    );
    const callsAfterMount = vi.mocked(columnAutoWidth.computeAutoColumnSizes).mock.calls.length;

    const changedRows: AutoWidthRow[] = [
      { id: "9", shortField: "9", longField: "a-totally-different-value" },
    ];
    rerender(
      <ThemeProvider>
        <DataTable data={changedRows} columns={buildAutoColumns()} getRowId={(r) => r.id} />
      </ThemeProvider>,
    );

    expect(vi.mocked(columnAutoWidth.computeAutoColumnSizes).mock.calls.length).toBeGreaterThan(
      callsAfterMount,
    );
  });
});

describe("DataTable multi-button action column auto-fit (20-14)", () => {
  interface ActionRow {
    id: string;
  }
  const actionColumnHelper = createDataTableColumnHelper<ActionRow>();

  let originalScrollWidth: PropertyDescriptor | undefined;

  beforeEach(() => {
    mockOffsetDimensions(420, 1000);
    originalScrollWidth = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollWidth");
  });

  afterEach(() => {
    restoreOffsetDimensions();
    if (originalScrollWidth) {
      Object.defineProperty(HTMLElement.prototype, "scrollWidth", originalScrollWidth);
    } else {
      delete (HTMLElement.prototype as { scrollWidth?: number }).scrollWidth;
    }
  });

  it("sizes a multi-button action column at least as wide as the buttons' real rendered width plus their gap, not just their concatenated label text", () => {
    // jsdom performs no real layout - concatenated button text ("AcknowledgeSnooze") measures
    // tiny under the canvas-unsupported fallback, so without reading rendered geometry the column
    // would stay well under this. Stubbing `scrollWidth` per-element, keyed on THIS column's id
    // (not a blanket constant for every element - see the BACKLOG note on `mockOffsetDimensions`
    // being vacuous), proves the width genuinely comes from the rendered wrapper: reverting the
    // implementation to textContent-only measurement makes this assertion fail.
    const buttonWidth = 90;
    const gap = 6;
    const renderedButtonGroupWidth = buttonWidth * 2 + gap;
    Object.defineProperty(HTMLElement.prototype, "scrollWidth", {
      configurable: true,
      get(this: HTMLElement) {
        return this.classList.contains("au-data-table__td-content") &&
          this.dataset.columnId === "actions"
          ? renderedButtonGroupWidth
          : 0;
      },
    });

    const columns = [
      actionColumnHelper.accessor((row) => row, {
        id: "actions",
        header: "Actions",
        cell: () => (
          <div className="au-alerts__row-actions">
            <button type="button">Acknowledge</button>
            <button type="button">Snooze</button>
          </div>
        ),
      }),
    ];
    const data: ActionRow[] = [{ id: "1" }, { id: "2" }];

    render(
      <ThemeProvider>
        <DataTable data={data} columns={columns} getRowId={(row) => row.id} />
      </ThemeProvider>,
    );

    const width = Number.parseFloat(
      (screen.getByRole("columnheader", { name: "Actions" }) as HTMLElement).style.width,
    );
    expect(width).toBeGreaterThanOrEqual(renderedButtonGroupWidth);
  });
});

describe("DataTable background", () => {
  it("declares .au-data-table's background from the panel token, not a literal colour", () => {
    const rule = dataTableCss.match(/\.au-data-table\s*\{[^}]*\}/);
    expect(rule).not.toBeNull();
    expect(rule?.[0]).toMatch(/background:\s*var\(--au-color-background-panel\)/);
  });
});
