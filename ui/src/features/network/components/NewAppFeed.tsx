import { Badge, EmptyState, Panel } from "../../../design";
import { useNewAppFeed } from "../hooks/useNetworkActivity";

/**
 * "New app first seen" feed (plan step 8): chronological list of
 * `ActivityEvent::NewAppConnection` events. Agent-only per the plan's
 * Corrections - the fallback reports `degraded` for this topic, surfaced
 * here rather than silently showing an empty list.
 */
export function NewAppFeed() {
  const { entries, degradedReason, loading } = useNewAppFeed();

  if (degradedReason) {
    return (
      <Panel title="New apps">
        <EmptyState
          title="Requires the agent"
          description={`This feed needs the privileged agent (${degradedReason}).`}
        />
      </Panel>
    );
  }

  if (!loading && entries.length === 0) {
    return (
      <Panel title="New apps">
        <EmptyState title="No new apps seen yet" />
      </Panel>
    );
  }

  return (
    <Panel title="New apps">
      <ul className="au-network__new-app-feed">
        {entries.map((entry) => (
          <li key={entry.key}>
            <Badge tone="info">{new Date(entry.event.ts_unix_ms).toLocaleTimeString()}</Badge>{" "}
            <strong>{entry.event.app.display_name}</strong> connected to {entry.event.remote.ip}:
            {entry.event.remote.port} ({entry.event.transport})
          </li>
        ))}
      </ul>
    </Panel>
  );
}
