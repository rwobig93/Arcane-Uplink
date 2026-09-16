import { create } from "zustand";
import { persist } from "zustand/middleware";

/**
 * Home location for the Network map's arcs - a UI-only setting (plan's
 * "Home location" decision: "no backend change, stored in the existing UI
 * settings mechanism from 1-5"). `ui/src/app/store/uiStore.ts` is 1-5's
 * local-UI-state Zustand store but isn't in this item's edit ownership, so
 * this follows the exact same pattern (Zustand + `persist` to
 * `localStorage`) in a file this item owns, consumed by both the Settings
 * "Home location" section and the Network page/map.
 */
export interface HomeLocation {
  lat: number;
  lon: number;
}

export interface HomeLocationState {
  homeLocation: HomeLocation | null;
  setHomeLocation: (location: HomeLocation) => void;
  clearHomeLocation: () => void;

  /** Persists across sessions once the user dismisses the "no home location"
   * banner on the Network page without setting one - Settings still allows
   * setting it later. */
  bannerIgnored: boolean;
  ignoreBanner: () => void;
}

export const useHomeLocationStore = create<HomeLocationState>()(
  persist(
    (set) => ({
      homeLocation: null,
      setHomeLocation: (location) => set({ homeLocation: location }),
      clearHomeLocation: () => set({ homeLocation: null }),

      bannerIgnored: false,
      ignoreBanner: () => set({ bannerIgnored: true }),
    }),
    { name: "arcane-uplink-network-home-location" },
  ),
);
