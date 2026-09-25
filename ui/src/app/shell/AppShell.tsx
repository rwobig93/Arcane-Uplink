import { Outlet } from "react-router";

import { EffectsLayer, EffectsTierProvider, ThemeProvider, ToastProvider } from "../../design";
import { useUiStore } from "../store/uiStore";
import { DegradedModeBanner } from "./DegradedModeBanner";
import { Sidebar } from "./Sidebar";
import { StoragePersistenceBanner } from "./StoragePersistenceBanner";
import { Titlebar } from "./Titlebar";
import { useRequestNotificationPermission } from "./useRequestNotificationPermission";
import "./appShell.css";

/**
 * Root layout for every route (plan step 2-5): custom titlebar, persistent
 * sidebar nav, degraded-mode banner, and the design system's theme/effects
 * providers - wraps `ui/src/app/routes.tsx`'s flat route list via a
 * pathless layout route in `App.tsx` rather than editing that
 * (append-only) file.
 */
export function AppShell() {
  const themeId = useUiStore((s) => s.themeId);
  const setThemeId = useUiStore((s) => s.setThemeId);
  const effectsTierOverride = useUiStore((s) => s.effectsTierOverride);

  useRequestNotificationPermission();

  return (
    <ThemeProvider themeId={themeId} onThemeIdChange={setThemeId}>
      {/* `key` forces a remount (fresh WebGL context) whenever the user
          changes the Settings override, since `EffectsTierProvider` only
          reads `initialTier` once (lazy `useState` initializer) - see
          `ui/src/design/effects/tier/EffectsTierProvider.tsx`. The tier's
          own FPS-hysteresis auto-adjustment still runs from there on;
          "override" means "starting preference", not a permanent lock,
          which is intentional (spike 0-2's safety-net demotion still
          applies even to a manually-chosen tier). */}
      <EffectsTierProvider
        key={effectsTierOverride ?? "auto"}
        initialTier={effectsTierOverride ?? undefined}
      >
        <EffectsLayer>
          <ToastProvider>
            <div className="au-app-shell">
              <Titlebar />
              <div className="au-app-shell__body">
                <Sidebar />
                <main className="au-app-shell__main">
                  {/* Above the degraded-mode banner on purpose: "your
                      preferences are not being saved" is a defect in this
                      app, not a transient connection state, and it is the
                      only thing here the user must act on. */}
                  <StoragePersistenceBanner />
                  <DegradedModeBanner />
                  <div className="au-app-shell__content">
                    <Outlet />
                  </div>
                </main>
              </div>
            </div>
          </ToastProvider>
        </EffectsLayer>
      </EffectsTierProvider>
    </ThemeProvider>
  );
}
