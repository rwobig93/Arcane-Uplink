/**
 * Raw colour palette (non-semantic). Themes in `./themes.ts` map these onto
 * semantic roles (background, text, accent, status, glow) - components
 * should never import from here directly, only from `./themes.ts` /
 * `useTheme()`, so swapping a theme never requires touching component code.
 */
export const palette = {
  void: {
    950: "#05030a",
    900: "#0a0714",
    800: "#120d24",
    700: "#1b1533",
  },
  violet: {
    300: "#c9a9ff",
    400: "#b98bff",
    500: "#9d5cff",
    600: "#7c3aed",
  },
  cyan: {
    300: "#7fe9ff",
    400: "#4de8ff",
    500: "#3fd0ff",
    600: "#16b8e6",
  },
  amber: {
    400: "#ffd166",
    500: "#ffd500",
    600: "#ffb703",
  },
  crimson: {
    300: "#ff8ca3",
    400: "#ff6b8b",
    500: "#ff5c5c",
    600: "#ff3860",
  },
  green: {
    400: "#5cff8f",
    500: "#4ade80",
  },
  neutral: {
    0: "#ffffff",
    100: "#e8e3f5",
    300: "#b9b9c6",
    400: "#b8aed6",
    600: "#7a7096",
    900: "#000000",
  },
} as const;

export type PaletteColor = string;
