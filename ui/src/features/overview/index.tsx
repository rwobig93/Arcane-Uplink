import { EmptyState, Panel, StatCard } from "../../design";
import "./overview.css";

/**
 * Placeholder overview dashboard shell (item 1-5's scope for this
 * directory is "placeholder overview dashboard shell only" - the real
 * per-pillar summary tiles land with each pillar's own phase-3 item).
 * Every tile is an honest "no data yet" `StatCard`/`EmptyState`, never
 * fabricated numbers, per the plan's caveat about placeholder content.
 */
export default function OverviewPage() {
  return (
    <section className="au-overview">
      <h1 className="au-overview__title">Overview</h1>
      <div className="au-overview__grid">
        <StatCard label="CPU" value="—" status="neutral" />
        <StatCard label="Memory" value="—" status="neutral" />
        <StatCard label="Network" value="—" status="neutral" />
        <StatCard label="Reachability" value="—" status="neutral" />
      </div>
      <Panel title="Recent alerts">
        <EmptyState
          title="No alert data yet"
          description="Alert history appears here once the alerts pillar (item 1-3) and rule engine are wired up."
        />
      </Panel>
      <Panel title="Recent installs">
        <EmptyState
          title="No install data yet"
          description="Package install/update/remove events appear here once the installs pillar collectors land."
        />
      </Panel>
    </section>
  );
}
