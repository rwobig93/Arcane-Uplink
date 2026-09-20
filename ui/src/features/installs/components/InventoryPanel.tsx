import { useMemo, useState } from "react";

import { EmptyState, ExportButtons, Panel } from "../../../design";
import { useInventory } from "../hooks/useInventory";
import { distinctSourceKinds } from "../lib/distinctSources";
import { EMPTY_INVENTORY_FILTERS, filterInventory } from "../lib/inventoryFilter";
import { inventoryExportTable } from "../lib/inventoryExport";
import { InventoryFilterBar } from "./InventoryFilterBar";
import { InventoryTable } from "./InventoryTable";

/**
 * Inventory tab: filter bar + virtualised table + CSV/JSON export (plan
 * steps 3/7), all operating on the same already-loaded, already-filtered
 * client state (plan caveat: export must never trigger a separate
 * unbounded query).
 */
export function InventoryPanel() {
  const inventory = useInventory();
  const [filters, setFilters] = useState(EMPTY_INVENTORY_FILTERS);

  const filtered = useMemo(
    () => filterInventory(inventory.data ?? [], filters),
    [inventory.data, filters],
  );

  // Derived from the full fetched inventory, not `filtered` - so picking one
  // source doesn't shrink the option list to just that source.
  const sourceOptions = useMemo(() => distinctSourceKinds(inventory.data ?? []), [inventory.data]);

  const exportTable = useMemo(() => inventoryExportTable(filtered), [filtered]);

  if (!inventory.data) {
    return (
      <Panel title="Package inventory">
        <EmptyState
          title={inventory.error ? "Failed to load inventory" : "Loading inventory..."}
          description={inventory.error?.kind}
        />
      </Panel>
    );
  }

  return (
    <Panel title="Package inventory">
      <InventoryFilterBar filters={filters} onChange={setFilters} sourceOptions={sourceOptions} />
      <InventoryTable records={filtered} />
      <ExportButtons
        label="inventory"
        disabled={filtered.length === 0}
        onExportCsv={() => exportTable.download("installs-inventory", "csv")}
        onExportJson={() => exportTable.download("installs-inventory", "json")}
      />
    </Panel>
  );
}
