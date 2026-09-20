import { fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { ThemeProvider } from "../../theme/ThemeProvider";
import { mockOffsetDimensions, restoreOffsetDimensions } from "../../../test/mockOffsetDimensions";
import { createDataTableColumnHelper, DataTable } from "./DataTable";
import dataTableCss from "./dataTable.css?raw";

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

describe("DataTable background", () => {
  it("declares .au-data-table's background from the panel token, not a literal colour", () => {
    const rule = dataTableCss.match(/\.au-data-table\s*\{[^}]*\}/);
    expect(rule).not.toBeNull();
    expect(rule?.[0]).toMatch(/background:\s*var\(--au-color-background-panel\)/);
  });
});
