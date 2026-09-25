import { memo } from "react";

import { Disclosure, useTheme } from "../../../design";
import { heatmapColor, heatmapTextColor } from "../lib/heatmapColor";
import { useHistoryGroupsStore } from "../lib/resourcesHistoryStore";
import { CPU_CORES_SUBGROUP_ID } from "../lib/seriesGroups";

export interface CpuHeatmapProps {
  /** `null` while the live snapshot hasn't reported per-core data yet. */
  perCorePct: number[] | null;
}

/**
 * Per-core CPU load (plan step 6-8): a labelled CSS grid, not a `<canvas>`.
 * Each cell shows the core number and rounded percentage directly, tinted by
 * `heatmapColor`, so the reading is visible on-screen instead of living only
 * in a visually-hidden list. A missing/invalid reading renders "—", never
 * "0%", so a gap in the data can't be misread as an idle core.
 */
function CpuHeatmapComponent({ perCorePct }: CpuHeatmapProps) {
  const { theme } = useTheme();
  const stops = {
    success: theme.colors.status.success,
    warning: theme.colors.status.warning,
    danger: theme.colors.status.danger,
  };
  // Shared with `HistoryView`'s CPU-group "Cores" `Disclosure` (item 14-11 Decision 3) - same id,
  // same store, so the open/closed choice is consistent whichever Resources tab reaches it.
  const open = useHistoryGroupsStore((s) => s.openOverrides[CPU_CORES_SUBGROUP_ID] ?? false);
  const setOpen = useHistoryGroupsStore((s) => s.setOpen);

  return (
    <Disclosure
      title="Per-core load"
      open={open}
      onToggle={(next) => setOpen(CPU_CORES_SUBGROUP_ID, next)}
    >
      <div className="au-resources__heatmap">
        {perCorePct === null ? (
          <p className="au-resources__heatmap-empty">Loading per-core data...</p>
        ) : (
          <div
            className="au-resources__heatmap-grid"
            role="list"
            aria-label={`${perCorePct.length} CPU cores`}
          >
            {perCorePct.map((pct, i) => {
              const known = Number.isFinite(pct);
              const background = known ? heatmapColor(pct, stops) : theme.colors.background.panel;
              const color = known ? heatmapTextColor(background) : theme.colors.text.muted;
              const label = known ? `${Math.round(pct)}%` : "—";
              return (
                <div
                  key={i}
                  role="listitem"
                  className="au-resources__heatmap-cell"
                  style={{ backgroundColor: background, color }}
                  title={`Core ${i}: ${known ? label : "unknown"}`}
                >
                  <span className="au-resources__heatmap-cell-core">C{i}</span>
                  <span className="au-resources__heatmap-cell-pct">{label}</span>
                </div>
              );
            })}
          </div>
        )}
      </div>
    </Disclosure>
  );
}

/**
 * `React.memo` comparator for `CpuHeatmap`: the snapshot arrives over IPC as fresh JSON every 1
 * Hz tick, so `perCorePct` is a brand-new array reference each render even when every core's own
 * value is unchanged - a plain `React.memo(CpuHeatmapComponent)` would therefore be a no-op.
 * Compares element-wise instead (cheap; core count is small). `null` vs an array, or a length
 * change (core count changing), is always unequal. `Number.isNaN` is checked on both sides so a
 * NaN "unknown" reading doesn't spuriously compare unequal to itself, while a number transitioning
 * to/from NaN (known <-> unknown) still compares unequal and re-renders.
 */
function arePropsEqual(prev: CpuHeatmapProps, next: CpuHeatmapProps): boolean {
  const a = prev.perCorePct;
  const b = next.perCorePct;
  if (a === b) return true;
  if (a === null || b === null) return false;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    const av = a[i];
    const bv = b[i];
    if (av === bv) continue;
    if (Number.isNaN(av) && Number.isNaN(bv)) continue;
    return false;
  }
  return true;
}

export const CpuHeatmap = memo(CpuHeatmapComponent, arePropsEqual);
