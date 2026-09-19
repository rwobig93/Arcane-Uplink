import { useLiveNetworkView } from "../network/hooks/useLiveNetworkView";
import { useTargets } from "../reachability/hooks/useTargets";
import { useResourceSnapshot } from "../resources/hooks/useResourceSnapshot";
import { OverviewTile } from "./components/OverviewTile";
import { RecentAlertsPanel } from "./components/RecentAlertsPanel";
import { RecentInstallsPanel } from "./components/RecentInstallsPanel";
import { cpuTile, memoryTile, networkTile, reachabilityTile } from "./lib/tiles";
import "./overview.css";

/**
 * Overview dashboard: live summary tiles (CPU, memory, network throughput,
 * reachability) and recent-activity panels (alerts, installs), all fed by
 * the same pillar hooks and lib modules the pillar pages themselves use -
 * this feature never forks a hook or query, only reads and renders them.
 */
export default function OverviewPage() {
  const resources = useResourceSnapshot();
  const network = useLiveNetworkView();
  const targets = useTargets();

  return (
    <section className="au-overview">
      <h1 className="au-overview__title">Overview</h1>
      <div className="au-overview__grid">
        <OverviewTile label="CPU" to="/resources" tile={cpuTile(resources)} />
        <OverviewTile label="Memory" to="/resources" tile={memoryTile(resources)} />
        <OverviewTile label="Network" to="/network" tile={networkTile(network)} />
        <OverviewTile label="Reachability" to="/reachability" tile={reachabilityTile(targets)} />
      </div>
      <RecentAlertsPanel />
      <RecentInstallsPanel />
    </section>
  );
}
