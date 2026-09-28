import { Tabs } from "../../design";
import { AgentSection } from "./AgentSection";
import { AutostartSection } from "./AutostartSection";
import { ClearCacheSection } from "./ClearCacheSection";
import { CloseToTraySection } from "./CloseToTraySection";
import { HomeLocationSection } from "./HomeLocationSection";
import { LocalApiSection } from "./LocalApiSection";
import { LinkSpeedSection } from "./LinkSpeedSection";
import { NetworkLiveSection } from "./NetworkLiveSection";
import { NetworkRateUnitSection } from "./NetworkRateUnitSection";
import { NotificationChannelsSection } from "./NotificationChannelsSection";
import { ResourcesSection } from "./ResourcesSection";
import { RetentionSamplingSection } from "./RetentionSamplingSection";
import { ThemeSection } from "./ThemeSection";
import { UpdatesSection } from "./UpdatesSection";
import "./settings.css";

/**
 * Settings page (item 1-5, plan step 10). Sections are split into their own
 * files/components since each has independent state and, in `AgentSection`'s
 * case, an IPC-backed `Configure`-tier action - see each section's doc
 * comment for what is/isn't wired yet.
 */
export default function SettingsPage() {
  return (
    <section className="au-settings">
      <h1>Settings</h1>
      <Tabs
        items={[
          { id: "general", label: "General", content: <ThemeSection /> },
          { id: "data", label: "Data", content: <RetentionSamplingSection /> },
          { id: "location", label: "Location", content: <HomeLocationSection /> },
          { id: "resources", label: "Resources", content: <ResourcesSection /> },
          {
            id: "network",
            label: "Network",
            content: (
              <div className="au-settings-stack">
                <NetworkLiveSection />
                <NetworkRateUnitSection />
                <LinkSpeedSection />
              </div>
            ),
          },
          { id: "notifications", label: "Notifications", content: <NotificationChannelsSection /> },
          {
            id: "agent",
            label: "Agent",
            content: (
              <div className="au-settings-stack">
                <AgentSection />
                <LocalApiSection />
              </div>
            ),
          },
          {
            id: "startup",
            label: "Startup & tray",
            content: (
              <div className="au-settings-stack">
                <AutostartSection />
                <CloseToTraySection />
                <ClearCacheSection />
              </div>
            ),
          },
          { id: "updates", label: "Updates", content: <UpdatesSection /> },
        ]}
      />
    </section>
  );
}
