import { EmptyState, Tabs } from "../../design";
import { AlertsSection } from "./components/AlertsSection";
import { ChannelsSection } from "./components/ChannelsSection";
import { QuietHoursSection } from "./components/QuietHoursSection";
import { RulesSection } from "./components/RulesSection";
import { useChannels, useQuietHoursQuery, useRules } from "./hooks/useAlertsQueries";
import "./alerts.css";

/**
 * Alerts feature (`temp/todo/3-5-alerts-center-ui.md`): active/history
 * alert lists with ack/snooze, a rule editor, notification channel
 * configuration with test-send, and quiet hours.
 *
 * `alerts` is an agent-only pillar end to end (plan Corrections) - not
 * served by the in-process fallback - so this page shows the degraded
 * reason rather than rendering the config screens against no data whenever
 * no agent is connected. Desktop toast delivery itself is already wired
 * independent of this route (`ui/src-tauri/src/notifications.rs` subscribes
 * to `alerts::Topic::Toasts` for the app's lifetime), so this feature only
 * needs to own the monitoring/configuration screens.
 */
export default function AlertsPage() {
  const rules = useRules();
  const channels = useChannels();
  const quietHours = useQuietHoursQuery();

  const degraded = rules.degraded ?? channels.degraded ?? quietHours.degraded;
  if (degraded) {
    return (
      <section className="au-alerts">
        <h1>Alerts</h1>
        <EmptyState title="Alerts unavailable" description={degraded.reason} />
      </section>
    );
  }

  const loading = rules.loading || channels.loading || quietHours.loading;
  if (loading || !quietHours.data) {
    return (
      <section className="au-alerts">
        <h1>Alerts</h1>
        <EmptyState title="Loading alerts..." />
      </section>
    );
  }

  return (
    <section className="au-alerts">
      <h1>Alerts</h1>
      <Tabs
        items={[
          { id: "alerts", label: "Alerts", content: <AlertsSection /> },
          { id: "rules", label: "Rules", content: <RulesSection rules={rules.data ?? []} /> },
          {
            id: "channels",
            label: "Channels",
            content: <ChannelsSection channels={channels.data ?? []} />,
          },
          {
            id: "quiet-hours",
            label: "Quiet hours",
            content: <QuietHoursSection quietHours={quietHours.data} />,
          },
        ]}
      />
    </section>
  );
}
