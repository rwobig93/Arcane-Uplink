// Imported by path (not the `../../../../design` barrel) so this widget window's script never
// statically pulls in the design system's effects layer (OGL) - see item 7-5, `shared/Tile.tsx`'s
// identical comment.
import { Gauge } from "../../../../design/components/Gauge";
import { buildTiles, isPercentTileId, resolveTileIds, type TileValue } from "../../lib/tiles";
import type { WidgetBodyProps } from "../../registry/types";
import "./gauges.css";

/** A new gauges widget's starting selection - a small, curated set rather than every
 * percent-shaped tile at once (Decision 3). Any OTHER percent-shaped tile the user adds via the
 * picker (e.g. `gpu-vram`, a `disk:`/`disk-busy:` id) renders too - see `isPercentTileId`, which
 * this body now filters through instead of a fixed whitelist (17-7 Decision 2: gauges dropped
 * every tile outside a hardcoded three-id list, even ones the picker offered). */
const GAUGE_DEFAULT_TILE_IDS = ["cpu-load", "memory", "gpu-load"] as const;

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
 * Circular-gauge widget (item 14-17): a `Gauge` ring per configured tile, built from the same
 * `lib/tiles.ts` computations the tile-strip types already use, rather than re-deriving
 * percentages from the raw snapshot (Decision 3). Renders every percent-shaped tile the widget is
 * configured with - not just the original three - by filtering through `isPercentTileId` rather
 * than a hardcoded id whitelist (17-7 Decision 2), so a tile the settings picker offers can never
 * be silently dropped here. The GPU gauge is omitted, not shown as an "unknown" gauge, once
 * `buildTiles` reports no GPU - the same null-means-hidden contract `gpuTile` already implements.
 */
export function GaugesBody({ widget, feed }: WidgetBodyProps) {
  const tileIds = resolveTileIds(
    GAUGE_DEFAULT_TILE_IDS,
    widget.settings,
    feed.snapshot,
    false,
  ).filter(isPercentTileId);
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
