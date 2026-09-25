import { Gauge } from "../../../../design/components/Gauge";
import type { TilePreviewProps } from "../../registry/types";

/**
 * Mirrors `GaugesBody`'s own `statusFor`/`clampPct` (small, deliberate local duplicate rather
 * than importing from `GaugesBody.tsx`, which item 17-7 owns and this item must not edit - see
 * its "files owned" note). Any drift between the two is cosmetic only - the picker preview's ring
 * colour - never a behavioural bug: this file never decides what the live widget renders, only
 * how one already-selected tile looks in the picker row.
 */
function statusFor(value: number | null): "success" | "warning" | "danger" | "info" {
  if (value === null) return "info";
  if (value >= 90) return "danger";
  if (value >= 70) return "warning";
  return "success";
}

function clampPct(value: number | null): number {
  if (value === null || !Number.isFinite(value)) return 0;
  return Math.max(0, Math.min(100, value));
}

/**
 * `TilePickerCapability.Preview` for `gauges` (17-8 Defect 2): a real `Gauge` ring, matching what
 * `GaugesBody` actually renders, instead of the tile-strip `Tile` look every type previously got
 * from the picker regardless of what it rendered in production.
 */
export function GaugesTilePreview({ tile }: TilePreviewProps) {
  return (
    <Gauge
      value={clampPct(tile.raw)}
      label={tile.label}
      size={56}
      thickness={6}
      status={statusFor(tile.raw)}
      loading={tile.raw === null}
    />
  );
}
