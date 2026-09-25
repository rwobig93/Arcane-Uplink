// Imported by path (not the `../../../../design` barrel) so this widget window's script never
// statically pulls in the design system's effects layer (OGL) - see item 7-5, `shared/Tile.tsx`'s
// identical comment.
import { Gauge } from "../../../../design/components/Gauge";
import { buildTiles, resolveTileIds, type TileValue } from "../../lib/tiles";
import type { WidgetBodyProps } from "../../registry/types";
import "./gauges.css";

/** The three percent-shaped tile ids this widget can show a ring for (Decision 3). */
const GAUGE_TILE_IDS = ["cpu-load", "memory", "gpu-load"] as const;

/**
 * Status band cut points (Decision 4): reusing `resources/components/OverviewHud.tsx`'s own
 * `statusFor` thresholds (`>= 90` danger, `>= 70` warning, else success) rather than inventing a
 * third scheme - checked against that file during implementation per the plan's Risks note.
 * `null` (no reading yet) maps to `"info"`, matching `OverviewHud`'s own `statusFor(null)`.
 */
function statusFor(value: number | null): "success" | "warning" | "danger" | "info" {
  if (value === null) return "info";
  if (value >= 90) return "danger";
  if (value >= 70) return "warning";
  return "success";
}

/** Defensive clamp even though `Gauge` itself already clamps (plan step 3) - keeps this
 * component's own contract explicit rather than relying on the child's internals. */
function clampPct(value: number | null): number {
  if (value === null || !Number.isFinite(value)) return 0;
  return Math.max(0, Math.min(100, value));
}

/**
 * Circular-gauge widget (item 14-17): up to 3 `Gauge` rings (CPU load, memory, GPU load) built
 * from the same `lib/tiles.ts` percentage computations the tile-strip types already use, rather
 * than re-deriving percentages from the raw snapshot (Decision 3). The GPU gauge is omitted, not
 * shown as an "unknown" gauge, once `buildTiles` reports no GPU - the same null-means-hidden
 * contract `gpuTile` already implements.
 */
export function GaugesBody({ widget, feed }: WidgetBodyProps) {
  const tileIds = resolveTileIds(GAUGE_TILE_IDS, widget.settings, feed.snapshot, false).filter(
    (id): id is (typeof GAUGE_TILE_IDS)[number] =>
      (GAUGE_TILE_IDS as readonly string[]).includes(id),
  );
  const tiles: TileValue[] = buildTiles(feed.snapshot, tileIds);

  if (tiles.length === 0) {
    return (
      <div className="au-widget-gauges">
        <p className="au-widget-gauges__empty">No gauges selected.</p>
      </div>
    );
  }

  return (
    <div className="au-widget-gauges">
      {tiles.map((tile) => (
        <Gauge
          key={tile.id}
          value={clampPct(tile.raw)}
          label={tile.label}
          size={56}
          thickness={6}
          status={statusFor(tile.raw)}
          loading={tile.raw === null}
        />
      ))}
    </div>
  );
}
