function hexToRgb(hex: string): [number, number, number] {
  let h = hex.trim().replace("#", "");
  if (h.length === 3) {
    h = h
      .split("")
      .map((c) => c + c)
      .join("");
  }
  const int = Number.parseInt(h, 16);
  if (Number.isNaN(int) || h.length !== 6) return [255, 255, 255];
  return [(int >> 16) & 255, (int >> 8) & 255, int & 255];
}

function lerp(a: number, b: number, t: number): number {
  return a + (b - a) * t;
}

export interface HeatmapColorStops {
  success: string;
  warning: string;
  danger: string;
}

/**
 * Interpolates a 0-100 load percentage across success -> warning -> danger
 * theme colours, for the per-core CPU heatmap (plan step 6). Plain
 * arithmetic on the theme's own status colours - no design-system internals
 * imported - so the heatmap stays in sync with theme changes without a
 * second colour palette to maintain.
 */
export function heatmapColor(pct: number, stops: HeatmapColorStops): string {
  const clamped = Math.max(0, Math.min(100, pct));
  const [from, to, t] =
    clamped < 50
      ? ([stops.success, stops.warning, clamped / 50] as const)
      : ([stops.warning, stops.danger, (clamped - 50) / 50] as const);
  const [r1, g1, b1] = hexToRgb(from);
  const [r2, g2, b2] = hexToRgb(to);
  const r = Math.round(lerp(r1, r2, t));
  const g = Math.round(lerp(g1, g2, t));
  const b = Math.round(lerp(b1, b2, t));
  return `rgb(${r}, ${g}, ${b})`;
}
