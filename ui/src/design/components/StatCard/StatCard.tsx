import type { ReactNode } from "react";

import { useTheme } from "../../theme/ThemeContext";
import { Panel } from "../Panel/Panel";
import "./statCard.css";

export type StatCardStatus = "success" | "warning" | "danger" | "info" | "neutral";

export interface StatCardProps {
  label: string;
  value?: ReactNode;
  unit?: string;
  trend?: { direction: "up" | "down" | "flat"; label?: string };
  status?: StatCardStatus;
  /** Skeleton/pulse loading state instead of a value. */
  loading?: boolean;
  glow?: boolean;
}

const TREND_GLYPH: Record<"up" | "down" | "flat", string> = { up: "▲", down: "▼", flat: "▬" };

/** A single labelled metric readout, chromed by `Panel`. */
export function StatCard({
  label,
  value,
  unit,
  trend,
  status = "neutral",
  loading,
  glow,
}: StatCardProps) {
  const { theme } = useTheme();
  const statusColor = status === "neutral" ? undefined : theme.colors.status[status];

  return (
    <Panel
      className="au-stat-card"
      glow={glow ? { color: statusColor ?? theme.colors.glow.primary } : undefined}
    >
      <div className="au-stat-card__label">{label}</div>
      {loading ? (
        <div className="au-stat-card__skeleton" aria-hidden="true" />
      ) : (
        <div
          className="au-stat-card__value"
          style={statusColor ? { color: statusColor } : undefined}
          // A long value is ellipsis-truncated (`statCard.css`) so it can
          // never wrap and grow the card's height - the full value stays
          // reachable via this native tooltip. Only set for string values;
          // a non-string `ReactNode` has no reasonable string form (would
          // otherwise render as `"[object Object]"`).
          title={typeof value === "string" ? value : undefined}
        >
          {value ?? "—"}
          {unit && <span className="au-stat-card__unit">{unit}</span>}
        </div>
      )}
      {trend && !loading && (
        <div className={`au-stat-card__trend au-stat-card__trend--${trend.direction}`}>
          <span aria-hidden="true">{TREND_GLYPH[trend.direction]}</span> {trend.label}
        </div>
      )}
    </Panel>
  );
}
