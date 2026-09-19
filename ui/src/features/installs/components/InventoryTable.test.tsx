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
