import { useCallback, useMemo, useState, type CSSProperties, type ReactNode } from "react";

import "../fonts/fonts.css";
import "./base.css";
import { themes, resolveThemeCssVars, type ThemeId } from "../tokens/themes";
import { ThemeContext } from "./ThemeContext";

export interface ThemeProviderProps {
  /** Initial theme; item 1-5 (Settings) owns persistence, this is just the starting value. */
  defaultThemeId?: ThemeId;
  /** Controlled theme id - if provided, the provider stops managing its own state. */
  themeId?: ThemeId;
  onThemeIdChange?: (id: ThemeId) => void;
  children: ReactNode;
}

/**
 * Applies the active theme's colours as CSS custom properties on a wrapper
 * element (via `resolveThemeCssVars`, not duplicated CSS) and exposes
 * `useTheme()` to descendants. Also the single place that loads
 * `fonts.css` so every consumer of the design system gets the self-hosted
 * fonts without importing them separately.
 */
export function ThemeProvider({
  defaultThemeId = "arcane",
  themeId: controlledThemeId,
  onThemeIdChange,
  children,
}: ThemeProviderProps) {
  const [uncontrolledThemeId, setUncontrolledThemeId] = useState<ThemeId>(defaultThemeId);
  const themeId = controlledThemeId ?? uncontrolledThemeId;
  const theme = themes[themeId];

  const setThemeId = useCallback(
    (id: ThemeId) => {
      setUncontrolledThemeId(id);
      onThemeIdChange?.(id);
    },
    [onThemeIdChange],
  );

  const style = useMemo<CSSProperties>(() => resolveThemeCssVars(theme) as CSSProperties, [theme]);

  const value = useMemo(() => ({ theme, themeId, setThemeId }), [theme, themeId, setThemeId]);

  return (
    <ThemeContext.Provider value={value}>
      <div className="au-theme-root" data-au-theme={themeId} style={style}>
        {children}
      </div>
    </ThemeContext.Provider>
  );
}
