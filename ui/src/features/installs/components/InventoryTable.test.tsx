import { fireEvent, render, screen } from "@testing-library/react";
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
    last_updated_unix_ms: null,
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

describe("InventoryTable default sort", () => {
  beforeEach(() => {
    mockOffsetDimensions(480, 800);
  });

  afterEach(() => {
    restoreOffsetDimensions();
  });

  function record(
    overrides: Partial<PackageRecord> & { key: string; name: string },
  ): PackageRecord {
    return {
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
      last_updated_unix_ms: null,
      ...overrides,
    };
  }

  it("sorts newest last-updated first, falling back to the install date when unknown", () => {
    const oldestUpdate = record({
      key: "oldest-update",
      name: "Oldest update",
      last_updated_unix_ms: 1_000,
    });
    const newestUpdate = record({
      key: "newest-update",
      name: "Newest update",
      last_updated_unix_ms: 3_000,
    });
    // No update events at all - falls back to its install date, which
    // would sort it first if the fallback didn't apply.
    const noUpdateRecentInstall = record({
      key: "no-update-recent-install",
      name: "No update recent install",
      installed_at_unix_ms: 5_000,
    });
    const noUpdateOrInstall = record({
      key: "no-update-or-install",
      name: "No update or install",
    });

    render(
      <ThemeProvider>
        <InventoryTable
          records={[oldestUpdate, noUpdateOrInstall, newestUpdate, noUpdateRecentInstall]}
        />
      </ThemeProvider>,
    );

    const names = screen.getAllByText(/^(Oldest update|Newest update|No update)/);
    expect(names.map((el) => el.textContent)).toEqual([
      "No update recent install",
      "Newest update",
      "Oldest update",
      "No update or install",
    ]);
  });
});

describe("InventoryTable size sort", () => {
  beforeEach(() => {
    mockOffsetDimensions(480, 800);
  });

  afterEach(() => {
    restoreOffsetDimensions();
  });

  function record(
    overrides: Partial<PackageRecord> & { key: string; name: string },
  ): PackageRecord {
    return {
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
      last_updated_unix_ms: null,
      ...overrides,
    };
  }

  // Byte counts chosen so the numeric order differs from the formatted
  // labels' lexicographic order ("1.0 KB" < "1000.0 KB" < "999 B" as
  // strings) - a string sort of the display label would pass this test by
  // accident otherwise, which is exactly the bug the fix has to avoid.
  const smallest = record({ key: "smallest", name: "Smallest package", size_bytes: 999 });
  const middle = record({ key: "middle", name: "Middle package", size_bytes: 1024 });
  const largest = record({ key: "largest", name: "Largest package", size_bytes: 1_024_000 });
  const unknownSize = record({ key: "unknown-size", name: "Unknown size package" });

  function nameOrder(): string[] {
    return screen
      .getAllByText(/^(Smallest|Middle|Largest|Unknown size) package$/)
      .map((el) => el.textContent ?? "");
  }

  function clickSizeHeader() {
    // Click the header's own text, not the far right edge of the `<th>` -
    // once a sort is active the header also renders an arrow glyph
    // (" ▲"/" ▼"), so match on a leading "Size" rather than the
    // exact string.
    fireEvent.click(screen.getByText(/^Size/));
  }

  it("sorts ascending by byte count on the first click, unknown size first - never 0", () => {
    render(
      <ThemeProvider>
        <InventoryTable records={[middle, unknownSize, largest, smallest]} />
      </ThemeProvider>,
    );

    clickSizeHeader();

    expect(nameOrder()).toEqual([
      "Unknown size package",
      "Smallest package",
      "Middle package",
      "Largest package",
    ]);
  });

  it("sorts descending by byte count on the second click, unknown size last", () => {
    render(
      <ThemeProvider>
        <InventoryTable records={[middle, unknownSize, largest, smallest]} />
      </ThemeProvider>,
    );

    clickSizeHeader();
    clickSizeHeader();

    expect(nameOrder()).toEqual([
      "Largest package",
      "Middle package",
      "Smallest package",
      "Unknown size package",
    ]);
  });

  it("renders a dash for unknown size and keeps the ~ approximation prefix", () => {
    // `last_updated_unix_ms` set on both records so neither also renders a
    // dash in the "Last updated" column - keeps this test's dash assertion
    // scoped to the Size column alone.
    const unknownSizeOnly = record({
      key: "unknown-size-only",
      name: "Unknown size only package",
      last_updated_unix_ms: 1_000,
    });
    const approximate = record({
      key: "approx",
      name: "Approx package",
      source: "Flatpak",
      size_bytes: 2048,
      last_updated_unix_ms: 1_000,
    });

    render(
      <ThemeProvider>
        <InventoryTable records={[unknownSizeOnly, approximate]} />
      </ThemeProvider>,
    );

    expect(screen.getByText("-")).toBeInTheDocument();
    expect(screen.getByText("~2.0 KB")).toBeInTheDocument();
  });
});
