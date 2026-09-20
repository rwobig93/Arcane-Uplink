import { create } from "zustand";
import { persist } from "zustand/middleware";

import type { EffectsTier, ThemeId } from "../../design";

/** `null` = auto (FPS-hysteresis-driven, the design system's default). */
export type EffectsTierOverride = EffectsTier | null;

export interface UiState {
  themeId: ThemeId;
  setThemeId: (id: ThemeId) => void;

  effectsTierOverride: EffectsTierOverride;
  setEffectsTierOverride: (tier: EffectsTierOverride) => void;

  sidebarCollapsed: boolean;
  toggleSidebar: () => void;

  /** Set only after the user ticks "I can see the tray icon" in Settings -
   * required because tray creation succeeding doesn't mean the icon is
   * visually visible (e.g. GNOME without the AppIndicator extension).
   *
   * The close-to-tray preference itself deliberately does NOT live here:
   * the host owns and persists it (`ui/src-tauri/src/tray_settings.rs`), so
   * the close guard cannot be left holding a stale webview default. */
  trayVisibleConfirmed: boolean;
  setTrayVisibleConfirmed: (confirmed: boolean) => void;
}

/**
 * Local-only UI state, persisted to `localStorage`. See
 * `ui/src/app/store/index.ts` for why this is Zustand rather than a Query -
 * none of this is derived from the agent connection.
 */
export const useUiStore = create<UiState>()(
  persist(
    (set) => ({
      themeId: "arcane",
      setThemeId: (id) => set({ themeId: id }),

      effectsTierOverride: null,
      setEffectsTierOverride: (tier) => set({ effectsTierOverride: tier }),

      sidebarCollapsed: false,
      toggleSidebar: () => set((s) => ({ sidebarCollapsed: !s.sidebarCollapsed })),

      trayVisibleConfirmed: false,
      setTrayVisibleConfirmed: (confirmed) => set({ trayVisibleConfirmed: confirmed }),
    }),
    { name: "arcane-uplink-ui-store" },
  ),
);
