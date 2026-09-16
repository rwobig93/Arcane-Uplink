import type { ReactElement } from "react";

import { EffectsLayer } from "../src/design/effects/EffectsLayer";
import { EffectsTierProvider } from "../src/design/effects/tier/EffectsTierProvider";
import { ThemeProvider } from "../src/design/theme/ThemeProvider";
import type { ThemeId } from "../src/design/tokens/themes";

/**
 * Per-story decorator wiring a story into a specific theme (+ a "full"
 * tier `EffectsTierProvider`/`EffectsLayer` so `Panel`'s `glow` prop and
 * any future glow-registering component render correctly in the
 * catalogue). Each `<Name>.stories.tsx` uses one of these per theme
 * variant, satisfying plan step 9 ("story/example per component covering
 * ... all three theme variants").
 */
export function withTheme(themeId: ThemeId) {
  return function ThemeDecorator(Story: () => ReactElement) {
    return (
      <EffectsTierProvider initialTier="full">
        <ThemeProvider defaultThemeId={themeId}>
          <EffectsLayer>
            <div style={{ padding: "1.5rem", minHeight: "100vh" }}>
              <Story />
            </div>
          </EffectsLayer>
        </ThemeProvider>
      </EffectsTierProvider>
    );
  };
}
