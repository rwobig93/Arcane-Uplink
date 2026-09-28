import { create } from "zustand";
import { persist } from "zustand/middleware";

import type { EffectsTier, ThemeId } from "../../design";

/** `null` = auto (FPS-hysteresis-driven, the design system's default). */
export type EffectsTierOverride = EffectsTier | null;

/**
 * Network throughput display unit (item 20-5): `"bits"` (Mbps home, decimal/1000-based - the
 * industry convention for link speed, auto-scaling to Kbps/Gbps) or `"bytes"` (this repo's
 * existing binary B/s-KB/s-MB/s-GB/s scaling, matching the byte totals shown alongside it). Rates
 * only - byte totals (e.g. endpoint totals) and disk readings never switch off bytes. See
 * `ui/src/lib/networkRate.ts`, the shared formatter this preference drives.
 */
export type NetworkRateUnit = "bits" | "bytes";

export interface UiState {
  themeId: ThemeId;
  setThemeId: (id: ThemeId) => void;

  effectsTierOverride: EffectsTierOverride;
  setEffectsTierOverride: (tier: EffectsTierOverride) => void;

  networkRateUnit: NetworkRateUnit;
  setNetworkRateUnit: (unit: NetworkRateUnit) => void;

  /**
   * Overview page disk ring selection (item 20-18): the mount point of the
   * disk whose I/O busy % the ring shows. `null` (the default) means "the
   * system disk" - i.e. follow `DiskStats.is_system` from the live resources
   * snapshot rather than pinning to a specific mount point. UI-only, no
   * agent round-trip.
   */
  overviewDisk: string | null;
  setOverviewDisk: (mountPoint: string | null) => void;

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
 *
 * **Durability is a property of the webview profile, not of this file**
 * (item 14-19). The write path here was measured correct: every `set()`
 * writes the complete payload synchronously, and on a healthy profile that
 * write survives an immediate `Stop-Process -Force` 7 times out of 7. What
 * can still go wrong is underneath: if the WebView2 profile's LevelDB
 * write-ahead log is corrupt, LevelDB truncates at the bad record on every
 * open and silently discards every write made after it - permanently, for
 * this whole key, not just `themeId`. Nothing observable from here
 * distinguishes that from working correctly, because the writes read back
 * fine until the next launch.
 *
 * So do not add retry, verification or a second copy of these fields here.
 * The host detects the condition from the storage engine's own log
 * (`ui/src-tauri/src/webview_storage.rs`) and
 * `ui/src/app/shell/StoragePersistenceBanner.tsx` surfaces it with an
 * explicit repair. Equally, do not move this off `localStorage`: the
 * `storage` event it raises is the live cross-window theme channel that
 * `ui/src/features/widgets/hooks/useSharedUiStore.ts` depends on.
 */
export const useUiStore = create<UiState>()(
  persist(
    (set) => ({
      themeId: "arcane",
      setThemeId: (id) => set({ themeId: id }),

      effectsTierOverride: null,
      setEffectsTierOverride: (tier) => set({ effectsTierOverride: tier }),

      networkRateUnit: "bits",
      setNetworkRateUnit: (unit) => set({ networkRateUnit: unit }),

      overviewDisk: null,
      setOverviewDisk: (mountPoint) => set({ overviewDisk: mountPoint }),

      sidebarCollapsed: false,
      toggleSidebar: () => set((s) => ({ sidebarCollapsed: !s.sidebarCollapsed })),

      trayVisibleConfirmed: false,
      setTrayVisibleConfirmed: (confirmed) => set({ trayVisibleConfirmed: confirmed }),
    }),
    { name: "arcane-uplink-ui-store" },
  ),
);
