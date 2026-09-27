import { Link } from "react-router";

import { StatCard } from "../../../design";
import type { TileView } from "../lib/tiles";

export interface OverviewTileProps {
  label: string;
  to: string;
  tile: TileView;
}

/**
 * One overview stat card (plan step 1/2): a status-toned `StatCard` linking
 * to its pillar page, with a native tooltip carrying the reason whenever the
 * value is unknown (loading/degraded/error) instead of a fabricated
 * placeholder.
 */
export function OverviewTile({ label, to, tile }: OverviewTileProps) {
  return (
    <Link
      to={to}
      className="au-overview__tile"
      title={tile.value === undefined ? tile.reason : undefined}
    >
      <StatCard
        label={label}
        value={tile.value}
        detail={tile.detail}
        status={tile.status}
        loading={tile.loading}
      />
    </Link>
  );
}
