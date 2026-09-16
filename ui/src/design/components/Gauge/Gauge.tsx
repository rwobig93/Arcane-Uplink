import { useId } from "react";

import { useTheme } from "../../theme/ThemeContext";
import "./gauge.css";

export interface GaugeProps {
  /** 0-100. */
  value: number;
  label?: string;
  size?: number;
  thickness?: number;
  status?: "success" | "warning" | "danger" | "info";
  loading?: boolean;
}

/**
 * Sigil-ring style circular gauge: an SVG ring with an animated
 * `stroke-dashoffset` fill (paint-only, not layout-triggering) plus a
 * faint rune tick pattern. No continuous rAF loop - only transitions when
 * `value` changes, so it sits outside the `EffectsLayer` tier budget.
 */
export function Gauge({
  value,
  label,
  size = 120,
  thickness = 10,
  status = "info",
  loading,
}: GaugeProps) {
  const { theme } = useTheme();
  const clamped = Math.max(0, Math.min(100, value));
  const radius = (size - thickness) / 2;
  const circumference = 2 * Math.PI * radius;
  const offset = circumference * (1 - clamped / 100);
  const color = theme.colors.status[status];
  const gradientId = useId();

  return (
    <div
      className="au-gauge"
      style={{ width: size, height: size }}
      role="meter"
      aria-valuenow={loading ? undefined : clamped}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-label={label}
    >
      <svg width={size} height={size} viewBox={`0 0 ${size} ${size}`}>
        <defs>
          <linearGradient id={gradientId} x1="0%" y1="0%" x2="100%" y2="100%">
            <stop offset="0%" stopColor={color} stopOpacity={0.4} />
            <stop offset="100%" stopColor={color} stopOpacity={1} />
          </linearGradient>
        </defs>
        <circle
          className="au-gauge__track"
          cx={size / 2}
          cy={size / 2}
          r={radius}
          strokeWidth={thickness}
          fill="none"
        />
        {!loading && (
          <circle
            className="au-gauge__fill"
            cx={size / 2}
            cy={size / 2}
            r={radius}
            strokeWidth={thickness}
            fill="none"
            stroke={`url(#${gradientId})`}
            strokeDasharray={circumference}
            strokeDashoffset={offset}
            strokeLinecap="round"
            transform={`rotate(-90 ${size / 2} ${size / 2})`}
          />
        )}
      </svg>
      <div className="au-gauge__center">
        {loading ? (
          <span className="au-gauge__loading" aria-hidden="true" />
        ) : (
          <span className="au-gauge__value">{Math.round(clamped)}</span>
        )}
        {label && <span className="au-gauge__label">{label}</span>}
      </div>
    </div>
  );
}
