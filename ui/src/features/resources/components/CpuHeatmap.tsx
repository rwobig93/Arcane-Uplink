import { Panel, useTheme } from "../../../design";
import { heatmapColor, heatmapTextColor } from "../lib/heatmapColor";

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
export function CpuHeatmap({ perCorePct }: CpuHeatmapProps) {
  const { theme } = useTheme();
  const stops = {
    success: theme.colors.status.success,
    warning: theme.colors.status.warning,
    danger: theme.colors.status.danger,
  };

  return (
    <Panel title="Per-core load">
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
    </Panel>
  );
}
