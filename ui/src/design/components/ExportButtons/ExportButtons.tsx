import "./exportButtons.css";

export interface ExportButtonsProps {
  /** Label used in the accessible group name and button text, e.g. "inventory". */
  label: string;
  onExportCsv: () => void;
  onExportJson: () => void;
  disabled?: boolean;
}

/**
 * Generic CSV/JSON export control. Promoted from the installs feature
 * (item 3-2) since export affordances recur across phase-3 features - keep
 * it operating on already-loaded/filtered caller state, never triggering
 * its own data fetch.
 */
export function ExportButtons({ label, onExportCsv, onExportJson, disabled }: ExportButtonsProps) {
  return (
    <div className="au-export-buttons" role="group" aria-label={`Export ${label}`}>
      <button type="button" onClick={onExportCsv} disabled={disabled}>
        Export {label} CSV
      </button>
      <button type="button" onClick={onExportJson} disabled={disabled}>
        Export {label} JSON
      </button>
    </div>
  );
}
