import { Link } from "react-router";

import { Badge, EmptyState, Panel } from "../../../design";
import { useAlertHistory } from "../../alerts/hooks/useAlertsQueries";
import { formatDateTime, severityTone } from "../../alerts/lib/format";
import { takeRecentAlerts } from "../lib/recentAlerts";

/**
 * Recent alerts panel (plan step 3): reuses the alerts feature's own
 * `useAlertHistory` (agent-only end to end, per that feature's Corrections)
 * rather than forking a query - this panel only slices and renders.
 */
export function RecentAlertsPanel() {
  const history = useAlertHistory();
  const recent = takeRecentAlerts(history.data ?? []);

  return (
    <Panel title="Recent alerts" footer={<Link to="/alerts">Go to Alerts</Link>}>
      {history.degraded ? (
        <EmptyState title="Alerts unavailable" description={history.degraded.reason} />
      ) : recent.length === 0 ? (
        <EmptyState title={history.loading ? "Loading alerts..." : "No recent alerts"} />
      ) : (
        <ul className="au-overview__list">
          {recent.map((alert) => (
            <li key={alert.id}>
              <Badge tone={severityTone(alert.severity)}>{alert.severity}</Badge>{" "}
              <span className="au-overview__list-time">{formatDateTime(alert.fired_unix_ms)}</span>{" "}
              {alert.context.summary}
            </li>
          ))}
        </ul>
      )}
    </Panel>
  );
}
