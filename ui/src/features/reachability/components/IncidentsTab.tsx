import { useState } from "react";

import { ExportButtons } from "../../../design";
import { useIncidentLog } from "../hooks/useIncidentLog";
import { incidentsTable } from "../lib/export";
import type { HistoryRangeId } from "../lib/timeRanges";
import { IncidentLog } from "./IncidentLog";
import { IncidentReportActions } from "./IncidentReportActions";
import { RangePicker } from "./RangePicker";

export interface IncidentsTabProps {
  /** `null` shows every target's incidents. */
  targetId: string | null;
}

/** Incident log tab: its own range picker plus the read-only log (plan step 10). */
export function IncidentsTab({ targetId }: IncidentsTabProps) {
  const [range, setRange] = useState<HistoryRangeId>("24h");
  const { records, loading, degradedReason } = useIncidentLog(targetId, range);

  return (
    <div className="au-reachability__incidents-tab">
      <RangePicker value={range} onChange={setRange} />
      <ExportButtons
        label="incidents"
        disabled={records.length === 0}
        onExportCsv={() => incidentsTable(records).download("reachability-incidents", "csv")}
        onExportJson={() => incidentsTable(records).download("reachability-incidents", "json")}
      />
      <IncidentLog
        records={records}
        loading={loading}
        degradedReason={degradedReason}
        rowActions={(record) => <IncidentReportActions record={record} />}
      />
    </div>
  );
}
