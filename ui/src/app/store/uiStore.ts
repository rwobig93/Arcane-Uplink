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

  /** User's stated preference; only effective once the Rust side confirms a
   * tray was created AND the user has confirmed they can see it - see
   * `trayVisibleConfirmed` and `ui/src-tauri/src/tray.rs`. */
  closeToTrayEnabled: boolean;
  setCloseToTrayEnabled: (enabled: boolean) => void;

  /** Set only after the user ticks "I can see the tray icon" in Settings -
   * required because tray creation succeeding doesn't mean the icon is
   * visually visible (e.g. GNOME without the AppIndicator extension). */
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

      closeToTrayEnabled: false,
      setCloseToTrayEnabled: (enabled) => set({ closeToTrayEnabled: enabled }),

      trayVisibleConfirmed: false,
      setTrayVisibleConfirmed: (confirmed) => set({ trayVisibleConfirmed: confirmed }),
    }),
    { name: "arcane-uplink-ui-store" },
  ),
);
