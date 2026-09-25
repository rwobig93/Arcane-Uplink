/**
 * Turns the host's `localStorage` durability verdict
 * (`ui/src-tauri/src/webview_storage.rs`) into what the user is told.
 *
 * Split out of `StoragePersistenceBanner.tsx` the same way `degradedMode.ts`
 * is split out of `DegradedModeBanner.tsx`: the three states this has to get
 * right - not saving / repair scheduled / repair done - are then provable
 * without rendering anything.
 */
import type { UiStorageHealth } from "../ipc/types";

/** What the banner renders for a given host verdict. */
export interface StoragePersistenceNotice {
  tone: "warning" | "info";
  badge: string;
  headline: string;
  body: string;
  /** Label for the path line, and the path itself - `"-"` when the host
   * could not resolve one, never a fabricated placeholder. */
  pathLabel: string;
  path: string;
  /** Whether to offer the destructive repair. */
  offerReset: boolean;
}

/**
 * The whole decision, as a plain function of the host's answer, so the three
 * states (broken / repair scheduled / repair done) are provable without
 * rendering anything.
 *
 * Returns `null` for the two silent cases: a store that is fine, and one
 * that could not be inspected at all (`"unknown"` - a first launch, or a
 * non-WebView2 engine). Guessing "probably fine" there would be the same
 * class of mistake as the bug itself.
 */
export function deriveStoragePersistenceNotice(
  health: UiStorageHealth,
): StoragePersistenceNotice | null {
  if (health.resetApplied) {
    return {
      tone: "info",
      badge: "Preferences reset",
      headline: "Local UI preferences were reset",
      body:
        "The preference store could not be repaired, so it was moved aside and rebuilt. " +
        "Theme, effects and sidebar settings are back at their defaults and will be saved " +
        "normally from now on. Nothing was deleted - the old store is still on disk.",
      pathLabel: "Moved to",
      path: health.movedTo ?? "-",
      offerReset: false,
    };
  }

  if (health.durability !== "notDurable") return null;

  if (health.resetPending) {
    return {
      tone: "warning",
      badge: "Reset scheduled",
      headline: "Preferences will be reset the next time Arcane Uplink starts",
      body:
        "The current store will be moved aside, not deleted, and your theme, effects and " +
        "sidebar settings will go back to their defaults. Until then, changes still will " +
        "not be saved.",
      pathLabel: "Store",
      path: health.storePath ?? "-",
      offerReset: false,
    };
  }

  return {
    tone: "warning",
    badge: "Not saving",
    headline: "UI preferences are not being saved",
    body:
      "This app's browser storage is damaged, so theme, effects and sidebar changes are " +
      "discarded every time Arcane Uplink restarts. Resetting the store fixes it, at the " +
      "cost of the preferences currently held in it.",
    pathLabel: "Reported by the storage engine",
    path: health.detail ?? "-",
    offerReset: true,
  };
}
