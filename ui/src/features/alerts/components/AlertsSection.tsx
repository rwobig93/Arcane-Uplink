import { useState } from "react";

import { EmptyState, Tabs } from "../../../design";
import { useAcknowledgeAlert, useSnoozeAlert, useUnsnoozeAlert } from "../hooks/useAlertActions";
import { useActiveAlerts, useAlertHistory } from "../hooks/useAlertsQueries";
import { AlertsList } from "./AlertsList";

/** Active/history alert lists with ack/snooze row actions (plan step 3). */
export function AlertsSection() {
  const active = useActiveAlerts();
  const history = useAlertHistory();
  const [pendingAlertId, setPendingAlertId] = useState<number | null>(null);

  const { state: ackState, run: acknowledge } = useAcknowledgeAlert();
  const { state: snoozeState, run: snooze } = useSnoozeAlert();
  const { state: unsnoozeState, run: unsnooze } = useUnsnoozeAlert();

  const onAcknowledge = (alertId: number) => {
    setPendingAlertId(alertId);
    void acknowledge(alertId);
  };
  const onSnooze = (alertId: number, untilUnixMs: number) => {
    setPendingAlertId(alertId);
    void snooze(alertId, untilUnixMs);
  };
  const onUnsnooze = (alertId: number) => {
    setPendingAlertId(alertId);
    void unsnooze(alertId);
  };

  const rowActionError =
    ackState.status === "error"
      ? ackState
      : snoozeState.status === "error"
        ? snoozeState
        : unsnoozeState.status === "error"
          ? unsnoozeState
          : null;

  return (
    <div className="au-alerts__section">
      {rowActionError && <EmptyState title="Action failed" description={rowActionError.message} />}
      <Tabs
        items={[
          {
            id: "active",
            label: `Active (${active.data?.length ?? 0})`,
            content: (
              <AlertsList
                alerts={active.data ?? []}
                emptyMessage="No active alerts"
                onAcknowledge={onAcknowledge}
                onSnooze={onSnooze}
                onUnsnooze={onUnsnooze}
                ackState={ackState}
                snoozeState={snoozeState}
                unsnoozeState={unsnoozeState}
                pendingAlertId={pendingAlertId}
              />
            ),
          },
          {
            id: "history",
            label: "History",
            content: (
              <AlertsList
                alerts={history.data ?? []}
                emptyMessage="No alert history yet"
                onAcknowledge={onAcknowledge}
                onSnooze={onSnooze}
                onUnsnooze={onUnsnooze}
                ackState={ackState}
                snoozeState={snoozeState}
                unsnoozeState={unsnoozeState}
                pendingAlertId={pendingAlertId}
              />
            ),
          },
        ]}
      />
    </div>
  );
}
