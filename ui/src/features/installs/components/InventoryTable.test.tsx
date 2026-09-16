import { render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { ThemeProvider } from "../../../design";
import { mockOffsetDimensions, restoreOffsetDimensions } from "../../../test/mockOffsetDimensions";
import { InventoryTable } from "./InventoryTable";

type PackageRecord = generated.installs.PackageRecord;

function records(count: number): PackageRecord[] {
  return Array.from({ length: count }, (_, i) => ({
    key: `pkg-${i}`,
    name: `Package ${i}`,
    version: "1.0.0",
    publisher: "Acme",
    source: "Dpkg",
    attributions: [],
    scope: "System",
    install_location: null,
    installed_at_unix_ms: null,
    managed: true,
    hidden: false,
    app_identity_id: null,
    extra: {},
    size_bytes: null,
  }));
}

describe("InventoryTable virtualisation", () => {
  beforeEach(() => {
    // jsdom reports 0 for every element's offsetWidth/offsetHeight (the
    // dimensions @tanstack/react-virtual actually reads - see its
    // `getRect`), which would make it think the scroll viewport has zero
    // height and render nothing at all. A fixed non-zero size lets the
    // virtualizer behave like it would in a real, sized viewport so this
    // test can assert it only renders a windowed subset of a large list.
    mockOffsetDimensions(480, 800);
  });

  afterEach(() => {
    restoreOffsetDimensions();
  });

  it("renders far fewer row elements than the full inventory for a large list", () => {
    const total = 5000;
    render(
      <ThemeProvider>
        <InventoryTable records={records(total)} />
      </ThemeProvider>,
    );

    const renderedRows = screen.getAllByText(/^Package \d+$/);
    expect(renderedRows.length).toBeGreaterThan(0);
    expect(renderedRows.length).toBeLessThan(total);
  });

  it("still renders every row for a small list", () => {
    render(
      <ThemeProvider>
        <InventoryTable records={records(5)} />
      </ThemeProvider>,
    );
    expect(screen.getAllByText(/^Package \d+$/)).toHaveLength(5);
  });
});
