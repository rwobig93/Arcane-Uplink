import type { generated } from "../../../app/ipc/pillars";
import { EMPTY_INVENTORY_FILTERS, type InventoryFilters } from "../lib/inventoryFilter";
import { KNOWN_SOURCE_KINDS, sourceKey, sourceLabel } from "../lib/sourceLabels";

type PackageSourceKind = generated.installs.PackageSourceKind;

export interface InventoryFilterBarProps {
  filters: InventoryFilters;
  onChange: (filters: InventoryFilters) => void;
}

function dateInputValue(ms: number): string {
  return new Date(ms).toISOString().slice(0, 10);
}

function parseDateInput(value: string): number | null {
  return value === "" ? null : Date.parse(value);
}

/** Filter bar for the inventory table (plan step 3): text search, source multi-select, date range. */
export function InventoryFilterBar({ filters, onChange }: InventoryFilterBarProps) {
  const toggleSource = (source: PackageSourceKind) => {
    const key = sourceKey(source);
    const active = filters.sources.some((s) => sourceKey(s) === key);
    onChange({
      ...filters,
      sources: active
        ? filters.sources.filter((s) => sourceKey(s) !== key)
        : [...filters.sources, source],
    });
  };

  return (
    <div className="au-installs__filter-bar">
      <div className="au-installs__filter-field">
        <label htmlFor="installs-search">Search</label>
        <input
          id="installs-search"
          type="search"
          value={filters.search}
          placeholder="Name, publisher, version"
          onChange={(event) => onChange({ ...filters, search: event.target.value })}
        />
      </div>

      <fieldset className="au-installs__source-filter">
        <legend>Source</legend>
        {KNOWN_SOURCE_KINDS.map((source) => {
          const key = sourceKey(source);
          return (
            <label key={key} className="au-installs__source-checkbox">
              <input
                type="checkbox"
                checked={filters.sources.some((s) => sourceKey(s) === key)}
                onChange={() => toggleSource(source)}
              />
              {sourceLabel(source)}
            </label>
          );
        })}
      </fieldset>

      <div className="au-installs__filter-field">
        <label htmlFor="installs-date-start">Installed from</label>
        <input
          id="installs-date-start"
          type="date"
          value={filters.dateRange.start !== null ? dateInputValue(filters.dateRange.start) : ""}
          onChange={(event) =>
            onChange({
              ...filters,
              dateRange: { ...filters.dateRange, start: parseDateInput(event.target.value) },
            })
          }
        />
      </div>
      <div className="au-installs__filter-field">
        <label htmlFor="installs-date-end">Installed to</label>
        <input
          id="installs-date-end"
          type="date"
          value={filters.dateRange.end !== null ? dateInputValue(filters.dateRange.end) : ""}
          onChange={(event) =>
            onChange({
              ...filters,
              dateRange: { ...filters.dateRange, end: parseDateInput(event.target.value) },
            })
          }
        />
      </div>

      <button type="button" onClick={() => onChange(EMPTY_INVENTORY_FILTERS)}>
        Clear filters
      </button>
    </div>
  );
}
