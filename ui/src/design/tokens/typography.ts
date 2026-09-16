/**
 * Typography tokens: font family stacks (self-hosted, see
 * `../fonts/FONTS.md` for licence verification) and a shared type scale.
 * Fonts loaded once via `../fonts/fonts.css`, imported by `ThemeProvider`.
 */
export const fontFamily = {
  /** Display font - HUD headings, sigil/rune labels, panel titles. */
  display: '"Orbitron", "Segoe UI", system-ui, sans-serif',
  /** Readable UI font - body copy, table cells, form labels. */
  body: '"Inter", "Segoe UI", system-ui, sans-serif',
  /** Monospace - numeric readouts, IDs, status codes. */
  mono: '"JetBrains Mono", "Cascadia Code", ui-monospace, monospace',
} as const;

export const fontWeight = {
  regular: 400,
  medium: 500,
  semibold: 600,
  bold: 700,
  black: 900,
} as const;

export interface TypeScaleStep {
  fontSize: string;
  lineHeight: string;
  letterSpacing?: string;
}

/** Shared type scale (rem-based, 16px root). */
export const typeScale: Record<"xs" | "sm" | "base" | "lg" | "xl" | "2xl" | "3xl", TypeScaleStep> =
  {
    xs: { fontSize: "0.75rem", lineHeight: "1rem" },
    sm: { fontSize: "0.875rem", lineHeight: "1.25rem" },
    base: { fontSize: "1rem", lineHeight: "1.5rem" },
    lg: { fontSize: "1.125rem", lineHeight: "1.75rem" },
    xl: { fontSize: "1.5rem", lineHeight: "2rem", letterSpacing: "0.01em" },
    "2xl": { fontSize: "2rem", lineHeight: "2.5rem", letterSpacing: "0.02em" },
    "3xl": { fontSize: "2.75rem", lineHeight: "3rem", letterSpacing: "0.03em" },
  } as const;
