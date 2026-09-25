import { EmptyState, Skeleton, Tabs } from "../../design";
import { useInstallsCapabilities } from "./hooks/useInstallsCapabilities";
import { InventoryPanel } from "./components/InventoryPanel";
import { TimelinePanel } from "./components/TimelinePanel";
import "./installs.css";

/**
 * Installs feature (`temp/todo/3-2-install-timeline-ui.md`): a filterable
 * package inventory table, a day-grouped install/update/uninstall timeline
 * with version diffs, a Windows reliability/crash overlay, and CSV/JSON
 * export. Installs is agent-only (Corrections 2026-09-15) - the whole
 * feature shows the degraded reason without the agent, rather than a
 * per-panel degraded label.
 */
export default function InstallsPage() {
  const capabilities = useInstallsCapabilities();

  return (
    <section className="au-installs">
      <h1>Installs</h1>
      {capabilities.degraded ? (
        <EmptyState title="Agent required" description={capabilities.degraded.reason} />
      ) : !capabilities.data ? (
        capabilities.error ? (
          <EmptyState title="Failed to load installs" description={capabilities.error.kind} />
        ) : (
          // Page-shell skeleton (tabs bar + one panel-shaped block): neither
          // sub-panel is mounted yet while capabilities are still resolving,
          // so there's no real tab/panel shape to mirror beyond this.
          <div className="au-installs__page-skeleton" aria-label="Loading installs">
            <div className="au-installs__page-skeleton-tabs">
              <Skeleton variant="block" width="6rem" height="2rem" label="" />
              <Skeleton variant="block" width="6rem" height="2rem" label="" />
            </div>
            <Skeleton variant="block" height="20rem" />
          </div>
        )
      ) : (
        <Tabs
          items={[
            { id: "inventory", label: "Inventory", content: <InventoryPanel /> },
            {
              id: "timeline",
              label: "Timeline",
              content: <TimelinePanel capabilities={capabilities.data} />,
            },
          ]}
        />
      )}
    </section>
  );
}
