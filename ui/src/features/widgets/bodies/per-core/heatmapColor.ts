/**
 * Copied from `ui/src/features/resources/lib/heatmapColor.ts` (item 14-17, Decision 1) rather than
 * imported cross-feature: both functions are small, pure and dependency-free, and a widget window
 * is a separate, performance-budgeted webview - keeping the widget bundle from pulling in whatever
 * `resources/lib/heatmapColor.ts`'s module graph might grow to depend on later is worth the small
 * duplication cost. A future palette/threshold change to the source file will NOT automatically
 * propagate here - check both places.
 */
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
 * Interpolates a 0-100 load percentage across success -> warning -> danger theme colours, for the
 * per-core CPU grid widget. Plain arithmetic on the theme's own status colours - no design-system
 * internals imported - so the grid stays in sync with theme changes without a second palette.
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

/**
 * Picks black or white text so labels stay readable against a `heatmapColor` fill. Uses the
 * perceptual-luminance heuristic (ITU-R BT.601 weights) rather than full WCAG contrast maths -
 * good enough for a two-way light/dark choice and avoids pulling in a colour-contrast library.
 */
export function heatmapTextColor(rgb: string): string {
  const match = /rgb\((\d+),\s*(\d+),\s*(\d+)\)/.exec(rgb);
  if (!match) return "#ffffff";
  const r = Number(match[1]);
  const g = Number(match[2]);
  const b = Number(match[3]);
  const luminance = (0.299 * r + 0.587 * g + 0.114 * b) / 255;
  return luminance > 0.6 ? "#000000" : "#ffffff";
}
