import { Badge, createDataTableColumnHelper, DataTable, StatusGlyph } from "../../../design";
import type { generated } from "../../../app/ipc/pillars";
import type { ConfigureCommandState } from "../../../app/ipc/useConfigureCommand";
import { UNKNOWN_VALUE, formatDateTime, isAlertSnoozed, severityTone } from "../lib/format";
import { SnoozeControl } from "./SnoozeControl";

type AlertRecord = generated.alerts.AlertRecord;

export interface AlertsListProps {
  alerts: AlertRecord[];
  emptyMessage: string;
  onAcknowledge: (alertId: number) => void;
  onSnooze: (alertId: number, untilUnixMs: number) => void;
  onUnsnooze: (alertId: number) => void;
  ackState: ConfigureCommandState;
  snoozeState: ConfigureCommandState;
  unsnoozeState: ConfigureCommandState;
  /** The alert id currently pending a row action, so only that row's
   * buttons disable/show a pending state - not every row in the table. */
  pendingAlertId: number | null;
}

const columnHelper = createDataTableColumnHelper<AlertRecord>();

/**
 * Shared active/history alert table (plan step 3). Incident wording is
 * `AlertContext.summary` rendered as-is, per the plan's Corrections - never
 * reformatted from raw reachability/network/install fields. Ack/snooze/
 * unsnooze row actions call the Configure-tier commands via the hooks
 * passed in from `AlertsSection`.
 */
export function AlertsList({
  alerts,
  emptyMessage,
  onAcknowledge,
  onSnooze,
  onUnsnooze,
  ackState,
  snoozeState,
  unsnoozeState,
  pendingAlertId,
}: AlertsListProps) {
  const columns = [
    columnHelper.accessor((row) => row.severity, {
      id: "severity",
      header: "Severity",
      cell: (info) => <Badge tone={severityTone(info.getValue())}>{info.getValue()}</Badge>,
    }),
    columnHelper.accessor((row) => row.context.summary, {
      id: "summary",
      header: "Alert",
    }),
    columnHelper.accessor((row) => row.state, {
      id: "state",
      header: "State",
      cell: (info) => (
        <StatusGlyph
          tone={info.getValue() === "Firing" ? "danger" : "success"}
          label={info.getValue()}
        />
      ),
    }),
    columnHelper.accessor((row) => row.fired_unix_ms, {
      id: "fired",
      header: "Fired",
      cell: (info) => formatDateTime(info.getValue()),
    }),
    columnHelper.accessor((row) => row.acknowledged_by, {
      id: "acknowledged",
      header: "Acknowledged",
      cell: (info) => {
        const row = info.row.original;
        if (!row.acknowledged_at_unix_ms) return UNKNOWN_VALUE;
        return `${row.acknowledged_by ?? "unknown"} @ ${formatDateTime(row.acknowledged_at_unix_ms)}`;
      },
    }),
    columnHelper.accessor((row) => row.snoozed_until_unix_ms, {
      id: "snoozed",
      header: "Snoozed until",
      cell: (info) => formatDateTime(info.getValue()),
    }),
    columnHelper.accessor((row) => row, {
      id: "actions",
      header: "Actions",
      cell: (info) => {
        const row = info.getValue();
        const isPendingRow = pendingAlertId === row.id;
        const isSnoozed = isAlertSnoozed(row);
        return (
          <div className="au-alerts__row-actions">
            <button
              type="button"
              disabled={
                !!row.acknowledged_at_unix_ms || (isPendingRow && ackState.status === "pending")
              }
              onClick={() => onAcknowledge(row.id)}
            >
              {row.acknowledged_at_unix_ms ? "Acknowledged" : "Acknowledge"}
            </button>
            {isSnoozed ? (
              <button
                type="button"
                disabled={isPendingRow && unsnoozeState.status === "pending"}
                onClick={() => onUnsnooze(row.id)}
              >
                Unsnooze
              </button>
            ) : (
              <SnoozeControl
                disabled={isPendingRow && snoozeState.status === "pending"}
                onSnooze={(untilUnixMs) => onSnooze(row.id, untilUnixMs)}
              />
            )}
          </div>
        );
      },
    }),
  ];

  return (
    <DataTable
      data={alerts}
      columns={columns}
      getRowId={(row) => String(row.id)}
      height={420}
      rowHeight={48}
      emptyMessage={emptyMessage}
    />
  );
}
