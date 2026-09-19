import { lazy, Suspense, useMemo, useState } from "react";

import { Badge, EmptyState, Panel, Tabs } from "../../design";
import { useLiveNetworkView } from "./hooks/useLiveNetworkView";
import { useNetworkCapabilities } from "./hooks/useNetworkCapabilities";
import { deriveNetworkDataAvailability } from "./lib/degradedLabels";
import { staleLabel } from "./lib/liveActivity";
import { mapEndpointsFromFlows } from "./lib/mapEndpoints";
import { AppHistoryChart } from "./components/AppHistoryChart";
import { HomeLocationBanner } from "./components/HomeLocationBanner";
import { HostAggregateView } from "./components/HostAggregateView";
import { LiveAppTable } from "./components/LiveAppTable";
import { NewAppFeed } from "./components/NewAppFeed";
import "./network.css";

// MapLibre GL JS + deck.gl are the largest dependency this feature pulls in
// (see this item's Outcome notes) and only matter once the "Map" tab is
// actually opened, so they're code-split into their own chunk rather than
// bloating the app's initial bundle.
const NetworkMap = lazy(() =>
  import("./components/NetworkMap").then((m) => ({ default: m.NetworkMap })),
);

/**
 * Network feature (`temp/todo/3-3-network-ui.md`): live per-app bandwidth,
 * per-host aggregation, per-app history, a world map of active connections,
 * a "new app first seen" feed, and degraded-mode/encrypted-DNS labeling.
 */
export default function NetworkPage() {
  const live = useLiveNetworkView();
  const capabilities = useNetworkCapabilities();
  const availability = deriveNetworkDataAvailability(
    capabilities.data ?? live.data?.capabilities ?? null,
  );
  const [historyAppId, setHistoryAppId] = useState<string | null>(null);

  const apps = live.data?.apps ?? [];
  const liveFlows = live.data?.flows;
  const flows = useMemo(() => liveFlows ?? [], [liveFlows]);
  const mapEndpoints = useMemo(() => mapEndpointsFromFlows(flows), [flows]);
  const selectedApp = apps.find((a) => a.app.app_identity_id === historyAppId) ?? apps[0] ?? null;

  return (
    <section className="au-network">
      <h1>Network</h1>
      <HomeLocationBanner />

      {live.stale && (
        <div className="au-network__capability-banner" role="status">
          <Badge tone="warning">{staleLabel(live.degraded?.reason ?? live.error?.kind)}</Badge>
        </div>
      )}

      {(availability.byteCountsLabel || availability.visibilityLabel) && (
        <div className="au-network__capability-banner">
          {availability.byteCountsLabel && (
            <Badge tone="warning">{availability.byteCountsLabel}</Badge>
          )}
          {availability.visibilityLabel && (
            <Badge tone="warning">{availability.visibilityLabel}</Badge>
          )}
        </div>
      )}

      <Tabs
        items={[
          {
            id: "live",
            label: "Live",
            content: live.data ? (
              <LiveAppTable apps={apps} flows={flows} availability={availability} />
            ) : (
              <EmptyState
                title={live.degraded ? "Live traffic unavailable" : "Loading live traffic..."}
                description={live.degraded?.reason ?? live.error?.kind}
              />
            ),
          },
          {
            id: "hosts",
            label: "By host",
            content: <HostAggregateView flows={flows} availability={availability} />,
          },
          {
            id: "history",
            label: "History",
            content: (
              <Panel title="Per-app traffic history">
                <div className="au-network__app-select">
                  <label htmlFor="history-app-select">App</label>
                  <select
                    id="history-app-select"
                    value={selectedApp?.app.app_identity_id ?? ""}
                    onChange={(e) => setHistoryAppId(e.target.value)}
                  >
                    {apps.map((a) => (
                      <option key={a.app.app_identity_id} value={a.app.app_identity_id}>
                        {a.app.display_name}
                      </option>
                    ))}
                  </select>
                </div>
                {selectedApp ? (
                  <AppHistoryChart
                    appIdentityId={selectedApp.app.app_identity_id}
                    appLabel={selectedApp.app.display_name}
                  />
                ) : (
                  <EmptyState title="No apps to chart yet" />
                )}
              </Panel>
            ),
          },
          {
            id: "map",
            label: "Map",
            content: (
              <Panel title="Endpoint map">
                <p className="au-network__map-note">
                  Endpoints are plotted from the agent&apos;s GeoIP enrichment. Private addresses
                  and - without the agent - every endpoint have no known position, so they are left
                  off the map rather than placed at 0,0. Arcs need a home location.
                </p>
                <Suspense fallback={<EmptyState title="Loading map..." />}>
                  <NetworkMap endpoints={mapEndpoints} />
                </Suspense>
              </Panel>
            ),
          },
          { id: "new-apps", label: "New apps", content: <NewAppFeed /> },
        ]}
      />
    </section>
  );
}
