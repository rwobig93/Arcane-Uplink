// `useTheme` imported by path (not the `../../../../design` barrel) so this widget window's
// script never statically pulls in the design system's effects layer (OGL) - see item 7-5,
// `shared/Tile.tsx`'s identical comment.
import { useTheme } from "../../../../design/theme/ThemeContext";
import type { WidgetBodyProps } from "../../registry/types";
import { heatmapColor, heatmapTextColor } from "./heatmapColor";
import "./per-core.css";

/**
 * Per-core CPU load grid (item 14-17): mirrors `resources/components/CpuHeatmap.tsx`'s CSS-grid
 * layout (not a `<canvas>`) and colour scheme, sized down for a widget window (Decision 1/2) -
 * see `heatmapColor.ts`'s attribution comment for why the colour helpers are copied rather than
 * imported cross-feature. A missing/invalid core reading renders "—", never a fabricated "0%", so
 * a gap in the data can't be misread as an idle core - same contract `CpuHeatmap` uses.
 */
export function PerCoreBody({ feed }: WidgetBodyProps) {
  const { theme } = useTheme();
  const perCorePct = feed.snapshot?.cpu.per_core_pct ?? null;
  const stops = {
    success: theme.colors.status.success,
    warning: theme.colors.status.warning,
    danger: theme.colors.status.danger,
  };

  if (perCorePct === null) {
    return (
      <div className="au-widget-per-core">
        <p className="au-widget-per-core__empty">Loading per-core data...</p>
      </div>
    );
  }

  return (
    <div className="au-widget-per-core">
      <div
        className="au-widget-per-core__grid"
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
              className="au-widget-per-core__cell"
              style={{ backgroundColor: background, color }}
              title={`Core ${i}: ${known ? label : "unknown"}`}
            >
              <span className="au-widget-per-core__cell-core">C{i}</span>
              <span className="au-widget-per-core__cell-pct">{label}</span>
            </div>
          );
        })}
      </div>
    </div>
  );
}
