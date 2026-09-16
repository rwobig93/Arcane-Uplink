import "augmented-ui/augmented-ui.min.css";
import { useRef, type ReactNode } from "react";

import { useGlowRegion } from "../../effects/EffectsLayerContext";
import { useTheme } from "../../theme/ThemeContext";
import "./panel.css";

export interface PanelGlowOptions {
  color?: string;
  intensity?: number;
}

export interface PanelProps {
  title?: ReactNode;
  children?: ReactNode;
  className?: string;
  /**
   * `augmented-ui` clip-path chrome string (corner "rune" decorations +
   * border style). Defaults to all four corners clipped with a border;
   * pass e.g. `"tl-clip tr-2-clip-x br-clip bl-clip border"` for a
   * different rune pattern.
   */
  augmented?: string;
  /**
   * Opt into an `EffectsLayer` glow around this panel instead of a CSS
   * blur - `true` uses the theme's primary glow colour, or pass a colour
   * override. Omit for no glow.
   */
  glow?: boolean | PanelGlowOptions;
  footer?: ReactNode;
}

const DEFAULT_AUGMENTED = "tl-clip tr-clip br-clip bl-clip border";

/**
 * Base chrome for most other design-system components: `augmented-ui`
 * clip-path framing plus an optional `EffectsLayer` glow registration.
 * Never applies its own `filter: blur()` - see plan caveats.
 */
export function Panel({
  title,
  children,
  className,
  augmented = DEFAULT_AUGMENTED,
  glow,
  footer,
}: PanelProps) {
  const ref = useRef<HTMLDivElement>(null);
  const { theme } = useTheme();

  const glowOptions: { color: string; intensity?: number } | null = !glow
    ? null
    : glow === true
      ? { color: theme.colors.glow.primary }
      : { color: glow.color ?? theme.colors.glow.primary, intensity: glow.intensity };
  useGlowRegion(ref, glowOptions);

  return (
    <section
      ref={ref}
      className={["au-panel", className].filter(Boolean).join(" ")}
      data-augmented-ui={augmented}
    >
      {title !== undefined && <header className="au-panel__header">{title}</header>}
      <div className="au-panel__body">{children}</div>
      {footer !== undefined && <footer className="au-panel__footer">{footer}</footer>}
    </section>
  );
}
