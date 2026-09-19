import type { ThemeEffectsConfig } from "../effects/scenes/types";
import { palette } from "./colors";

/** Semantic colour roles every component reads - never a raw palette value. */
export interface ThemeColors {
  background: { base: string; raised: string; panel: string };
  border: { default: string; strong: string };
  text: { primary: string; secondary: string; muted: string; inverse: string };
  accent: { primary: string; secondary: string };
  status: { success: string; warning: string; danger: string; info: string };
  glow: { primary: string; secondary: string };
  focusRing: string;
}

export interface Theme {
  id: "arcane" | "hologram" | "runes" | "high-contrast";
  label: string;
  colors: ThemeColors;
  /** Ambient glow/bloom opacity multiplier; high-contrast keeps this at 0
   * so accessible text is never softened by a bloom pass (see EffectsLayer). */
  glowIntensity: number;
  /** `EffectsLayer`'s ambient background scene for this theme (kind, palette, pace) - see `effects/scenes/`. */
  effects?: ThemeEffectsConfig;
}

const arcane: Theme = {
  id: "arcane",
  label: "Arcane",
  glowIntensity: 1,
  // Matches the sigil/particle blend this theme has always used, now
  // driven through `SigilScene`'s palette uniforms instead of hard-coded
  // GLSL constants.
  effects: {
    scene: "sigil",
    palette: { primary: palette.cyan[500], secondary: palette.violet[500] },
    speed: 1,
  },
  colors: {
    background: { base: palette.void[950], raised: palette.void[900], panel: palette.void[800] },
    border: { default: "rgba(157, 92, 255, 0.35)", strong: "rgba(157, 92, 255, 0.6)" },
    text: {
      primary: palette.neutral[100],
      secondary: palette.neutral[400],
      muted: palette.neutral[600],
      inverse: palette.void[950],
    },
    accent: { primary: palette.violet[500], secondary: palette.cyan[500] },
    status: {
      success: palette.green[500],
      warning: palette.amber[600],
      danger: palette.crimson[600],
      info: palette.cyan[500],
    },
    glow: { primary: palette.violet[500], secondary: palette.cyan[500] },
    focusRing: palette.cyan[500],
  },
};

const hologram: Theme = {
  id: "hologram",
  label: "Hologram",
  glowIntensity: 1,
  // Cyan scanlines + grid floor + flickering glyph field (`HologramScene`);
  // a touch slower than Arcane's sigil for a calmer, more "projected" feel.
  effects: {
    scene: "hologram",
    palette: { primary: palette.cyan[500], secondary: "#7fffd4" },
    speed: 0.6,
  },
  colors: {
    background: { base: "#030b12", raised: "#06141f", panel: "#0a1c2b" },
    border: { default: "rgba(63, 208, 255, 0.35)", strong: "rgba(63, 208, 255, 0.6)" },
    text: { primary: "#dff7ff", secondary: "#a9d8e6", muted: "#6a8b96", inverse: "#030b12" },
    accent: { primary: palette.cyan[500], secondary: "#7fffd4" },
    status: {
      success: palette.green[500],
      warning: palette.amber[400],
      danger: palette.crimson[400],
      info: palette.cyan[300],
    },
    glow: { primary: palette.cyan[500], secondary: "#7fffd4" },
    focusRing: "#7fffd4",
  },
};

/**
 * Runes: a stone-and-ember theme built around `RunesScene`'s procedural
 * rock background (noise-based stone with cracks, a sparse grid of glowing
 * rune glyphs). Warm stone greys for the base UI, an ember glow (matching
 * `effects.palette`/`glow`) for accents - see `theme-contrast.test.tsx`
 * for the numeric WCAG contrast proof (accent.primary >= 4.5:1 against
 * every background) alongside the axe check every theme gets.
 */
const runes: Theme = {
  id: "runes",
  label: "Runes",
  glowIntensity: 1,
  effects: {
    scene: "runes",
    palette: { primary: "#ff9d52", secondary: "#ff5233" },
    // Slower than Arcane/Hologram - a calm, staggered rune-glow pace rather
    // than continuous motion (plan: "each rune fades its glow in and out
    // on its own staggered timer").
    speed: 0.5,
  },
  colors: {
    background: { base: "#161310", raised: "#1e1a16", panel: "#26211b" },
    border: { default: "rgba(255, 157, 82, 0.3)", strong: "rgba(255, 157, 82, 0.55)" },
    text: {
      primary: "#f2ece2",
      secondary: "#c9bfae",
      muted: "#a89a86",
      inverse: "#161310",
    },
    accent: { primary: "#ff9d52", secondary: "#ffcf8a" },
    status: {
      success: palette.green[500],
      warning: palette.amber[500],
      danger: palette.crimson[500],
      info: palette.cyan[400],
    },
    glow: { primary: "#ff9d52", secondary: "#ff5233" },
    focusRing: "#ffcf8a",
  },
};

/**
 * High-contrast: pure black/white base pair (21:1) plus accent colours each
 * individually verified >= 4.5:1 against `background.base` - see the
 * contrast-ratio unit test in `theme-contrast.test.ts`, which asserts this
 * for every text/status colour against both backgrounds, not just at
 * design time. Glow is disabled entirely (`glowIntensity: 0`): bloom/blur
 * softening would work against, not for, an accessibility-focused theme.
 */
const highContrast: Theme = {
  id: "high-contrast",
  label: "High Contrast",
  glowIntensity: 0,
  // No ambient scene, for the same reason `glowIntensity` is 0 above.
  effects: {
    scene: "none",
    palette: { primary: "#ffffff", secondary: "#ffffff" },
    speed: 0,
  },
  colors: {
    background: { base: "#000000", raised: "#000000", panel: "#050505" },
    border: { default: "#ffffff", strong: "#ffffff" },
    text: {
      primary: "#ffffff",
      secondary: "#ffffff",
      muted: palette.neutral[300],
      inverse: "#000000",
    },
    accent: { primary: palette.cyan[400], secondary: palette.amber[500] },
    status: {
      success: palette.green[400],
      warning: palette.amber[500],
      danger: palette.crimson[500],
      info: palette.cyan[400],
    },
    glow: { primary: "#ffffff", secondary: "#ffffff" },
    focusRing: "#ffffff",
  },
};

export const themes = { arcane, hologram, runes, "high-contrast": highContrast } as const;
export type ThemeId = keyof typeof themes;
export const themeIds = Object.keys(themes) as ThemeId[];

/** CSS custom-property name for a given colour token path, e.g. `background.base` -> `--au-color-background-base`. */
export function cssVarName(path: string): string {
  return `--au-color-${path.replace(/\./g, "-")}`;
}

function toKebabCase(input: string): string {
  return input.replace(/([a-z0-9])([A-Z])/g, "$1-$2").toLowerCase();
}

function flattenColors(colors: ThemeColors): Record<string, string> {
  const out: Record<string, string> = {};
  for (const [group, value] of Object.entries(colors)) {
    if (typeof value === "string") {
      out[toKebabCase(group)] = value;
    } else {
      for (const [key, v] of Object.entries(value as Record<string, string>)) {
        out[`${toKebabCase(group)}.${toKebabCase(key)}`] = v;
      }
    }
  }
  return out;
}

/**
 * Resolves a theme to a flat map of CSS custom-property name -> value,
 * applied by `ThemeProvider` and independently exercised by the
 * theme-token-resolution unit test (pure function, no DOM required).
 */
export function resolveThemeCssVars(theme: Theme): Record<string, string> {
  const flat = flattenColors(theme.colors);
  const vars: Record<string, string> = {};
  for (const [path, value] of Object.entries(flat)) {
    vars[cssVarName(path)] = value;
  }
  vars["--au-glow-intensity"] = String(theme.glowIntensity);
  return vars;
}

/** Dot-path lookup into a theme's colours, e.g. `resolveThemeToken(arcane, "accent.primary")`. */
export function resolveThemeToken(theme: Theme, path: string): string {
  const parts = path.split(".");
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  let node: any = theme.colors;
  for (const part of parts) {
    node = node?.[part];
  }
  if (typeof node !== "string") {
    throw new Error(`resolveThemeToken: unknown token path "${path}"`);
  }
  return node;
}
