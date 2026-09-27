import type { CSSProperties, ReactNode } from "react";

import { useTheme } from "../../theme/ThemeContext";
import { Panel } from "../Panel/Panel";
import "./statCard.css";

export type StatCardStatus = "success" | "warning" | "danger" | "info" | "neutral";

export interface StatCardProps {
  label: string;
  value?: ReactNode;
  unit?: string;
  /**
   * Optional secondary line rendered beneath `value` in smaller, dimmer
   * text - e.g. the used/total figure behind a short percentage (19-1).
   * Omit entirely for callers that only ever have one figure to show;
   * existing callers are unaffected since this defaults to not rendering
   * anything.
   */
  detail?: ReactNode;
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
  detail,
  trend,
  status = "neutral",
  loading,
  glow,
}: StatCardProps) {
  const { theme } = useTheme();
  const statusColor = status === "neutral" ? undefined : theme.colors.status[status];
  // `statCard.css` reads `--au-stat-card-chars` to compute a fit-to-width
  // font-size for the value - only meaningful for a string `value` (a
  // non-string `ReactNode` has no known length, same branch as `title`
  // below). Left unset, the stylesheet falls back to the original fixed
  // size and its ellipsis-truncation fallback.
  //
  // `--au-stat-card-unit-chars` is the same idea for `unit`: the value and
  // the unit share one line, so `statCard.css` must reserve the unit
  // span's own (fixed-size, unscaled) width before fitting the value text
  // to what is left - see item 17-12.
  const valueStyle:
    | (CSSProperties & { "--au-stat-card-chars"?: number; "--au-stat-card-unit-chars"?: number })
    | undefined =
    statusColor || typeof value === "string" || unit
      ? {
          ...(statusColor ? { color: statusColor } : undefined),
          ...(typeof value === "string" ? { "--au-stat-card-chars": value.length } : undefined),
          ...(unit ? { "--au-stat-card-unit-chars": unit.length } : undefined),
        }
      : undefined;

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
          style={valueStyle}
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
      {detail !== undefined && !loading && (
        <div
          className="au-stat-card__detail"
          // Same ellipsis-truncation-needs-a-tooltip reasoning as the value
          // above (17-1) - only meaningful for a string `detail`.
          title={typeof detail === "string" ? detail : undefined}
        >
          {detail}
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
