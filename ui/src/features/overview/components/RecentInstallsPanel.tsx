import { useMemo } from "react";
import { Link } from "react-router";

import { Badge, EmptyState, Panel } from "../../../design";
import { useInstallEvents } from "../../installs/hooks/useInstallEvents";
import { eventTimeRangeFor, type EventRangeId } from "../../installs/lib/eventRange";
import { eventKindLabel } from "../../installs/lib/timeline";
import { formatDateTime } from "../../alerts/lib/format";

export const RECENT_INSTALLS_LIMIT = 5;
export const RECENT_INSTALLS_RANGE_ID: EventRangeId = "30d";

/**
 * Recent installs panel (plan step 4): reuses the installs feature's own
 * `useInstallEvents` (agent-only, newest-first per its store ordering) with
 * a 30-day lookback and a server-side row cap, rather than forking a query.
 */
export function RecentInstallsPanel() {
  const range = useMemo(() => eventTimeRangeFor(RECENT_INSTALLS_RANGE_ID), []);
  const events = useInstallEvents(range, RECENT_INSTALLS_LIMIT);
  const recent = events.data ?? [];

  return (
    <Panel title="Recent installs" footer={<Link to="/installs">Go to Installs</Link>}>
      {events.degraded ? (
        <EmptyState title="Installs unavailable" description={events.degraded.reason} />
      ) : recent.length === 0 ? (
        <EmptyState title={events.loading ? "Loading installs..." : "No recent installs"} />
      ) : (
        <ul className="au-overview__list">
          {recent.map((event) => (
            <li key={`${event.package.key}-${event.ts_unix_ms}`}>
              <Badge tone="neutral">{eventKindLabel(event.kind)}</Badge>{" "}
              <span className="au-overview__list-time">{formatDateTime(event.ts_unix_ms)}</span>{" "}
              {event.package.name}
            </li>
          ))}
        </ul>
      )}
    </Panel>
  );
}
