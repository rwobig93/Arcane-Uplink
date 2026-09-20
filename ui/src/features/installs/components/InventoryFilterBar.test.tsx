import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { ThemeProvider } from "../../../design";
import { EMPTY_INVENTORY_FILTERS } from "../lib/inventoryFilter";
import { InventoryFilterBar } from "./InventoryFilterBar";

type PackageSourceKind = generated.installs.PackageSourceKind;

describe("InventoryFilterBar source options", () => {
  it("renders exactly the supplied source options, not every known source kind", () => {
    const sourceOptions: PackageSourceKind[] = ["Winget", "Flatpak", { Other: "CustomStore" }];

    render(
      <ThemeProvider>
        <InventoryFilterBar
          filters={EMPTY_INVENTORY_FILTERS}
          onChange={() => {}}
          sourceOptions={sourceOptions}
        />
      </ThemeProvider>,
    );

    expect(screen.getByRole("checkbox", { name: "winget" })).toBeInTheDocument();
    expect(screen.getByRole("checkbox", { name: "Flatpak" })).toBeInTheDocument();
    expect(screen.getByRole("checkbox", { name: "CustomStore" })).toBeInTheDocument();
    // A source the app knows about but that has no packages in this
    // inventory - must not appear, which is the defect this fix corrects.
    expect(screen.queryByRole("checkbox", { name: "dpkg/apt" })).not.toBeInTheDocument();
    expect(screen.getAllByRole("checkbox")).toHaveLength(3);
  });

  it("renders no source checkboxes for an empty inventory", () => {
    render(
      <ThemeProvider>
        <InventoryFilterBar
          filters={EMPTY_INVENTORY_FILTERS}
          onChange={() => {}}
          sourceOptions={[]}
        />
      </ThemeProvider>,
    );

    expect(screen.queryAllByRole("checkbox")).toHaveLength(0);
  });

  it("keeps a selected source's checkbox visible and checked after it drops out of sourceOptions", () => {
    const filters = { ...EMPTY_INVENTORY_FILTERS, sources: ["Snap" as PackageSourceKind] };

    render(
      <ThemeProvider>
        <InventoryFilterBar filters={filters} onChange={() => {}} sourceOptions={["Winget"]} />
      </ThemeProvider>,
    );

    const snapCheckbox = screen.getByRole("checkbox", { name: "Snap" }) as HTMLInputElement;
    expect(snapCheckbox.checked).toBe(true);
    expect(screen.getByRole("checkbox", { name: "winget" })).toBeInTheDocument();
  });
});
