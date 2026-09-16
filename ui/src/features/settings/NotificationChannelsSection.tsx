import { Link } from "react-router";

import { Panel } from "../../design";

/**
 * Thin entry point into the real notification channel configuration UI,
 * which lives in the alerts feature (item 3-5:
 * `ui/src/features/alerts/components/ChannelsSection.tsx`). Settings does
 * not duplicate that form - it only links to it.
 */
export function NotificationChannelsSection() {
  return (
    <Panel title="Notification channels">
      <p>
        Desktop toast, webhook, Discord, Slack, ntfy, Gotify and SMTP channels are configured from
        the Alerts page.
      </p>
      <Link to="/alerts" className="au-settings-field--row">
        Go to Alerts &gt; Channels
      </Link>
    </Panel>
  );
}
