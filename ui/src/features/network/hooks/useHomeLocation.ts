import { useCallback, useState, useSyncExternalStore } from "react";

import { resolveCurrentLocation } from "../lib/geolocation";
import { useHomeLocationStore, type HomeLocation } from "../store/homeLocationStore";

/**
 * `zustand/persist` rehydrates `homeLocation` from `localStorage`
 * asynchronously (its `getItem` call is wrapped in a `.then()` chain even
 * for synchronous storage - see the Outcome notes on this item), so
 * `homeLocation` reads `null` both before rehydration has run AND once it
 * has run and genuinely found nothing. Consumers that show a "no home
 * location" prompt on a `null` read need this to tell the two apart -
 * without it, a prompt can flash (or, worse, on a slow read, actually
 * render) before the persisted value has been applied.
 */
function subscribeHomeLocationHydration(onChange: () => void): () => void {
  if (useHomeLocationStore.persist.hasHydrated()) return () => {};
  return useHomeLocationStore.persist.onFinishHydration(onChange);
}

function getHomeLocationHydrated(): boolean {
  return useHomeLocationStore.persist.hasHydrated();
}

export interface UseHomeLocationResult {
  homeLocation: HomeLocation | null;
  /** False until the persisted value has been read from storage. See
   * `subscribeHomeLocationHydration` above - callers must not decide "no
   * home location" while this is false. */
  hydrated: boolean;
  bannerIgnored: boolean;
  ignoreBanner: () => void;
  clearHomeLocation: () => void;
  /** Resolves the current position via the native OS location service
   * (`current_location` command) and, on success, sets it as the home
   * location. Named without a `use` prefix (despite calling
   * `resolveCurrentLocation`) so `react-hooks/rules-of-hooks` doesn't treat
   * it as a hook when consumers call it from a click handler. */
  setCurrentLocationFromDevice: () => Promise<void>;
  /** Sets an already-validated, manually entered location (see
   * `parseCoordinates`) and clears any previous resolution error. */
  setManualLocation: (location: HomeLocation) => void;
  resolving: boolean;
  /** Set only after a failed/unavailable resolution; cleared on the next attempt or a successful set. */
  error: string | null;
}

/**
 * Shared home-location state + "use current location" action, consumed by
 * both `HomeLocationSection` (Settings) and `HomeLocationBanner`/`NetworkMap`
 * (Network page) so the resolution/error-handling logic lives in one place.
 */
export function useHomeLocation(): UseHomeLocationResult {
  const hydrated = useSyncExternalStore(
    subscribeHomeLocationHydration,
    getHomeLocationHydrated,
    getHomeLocationHydrated,
  );
  const homeLocation = useHomeLocationStore((s) => s.homeLocation);
  const setHomeLocation = useHomeLocationStore((s) => s.setHomeLocation);
  const clearHomeLocation = useHomeLocationStore((s) => s.clearHomeLocation);
  const bannerIgnored = useHomeLocationStore((s) => s.bannerIgnored);
  const ignoreBanner = useHomeLocationStore((s) => s.ignoreBanner);

  const [resolving, setResolving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const setCurrentLocationFromDevice = useCallback(async () => {
    setResolving(true);
    setError(null);
    try {
      const result = await resolveCurrentLocation();
      if (result.status === "ok") {
        setHomeLocation(result.location);
      } else {
        setError(result.message);
      }
    } finally {
      setResolving(false);
    }
  }, [setHomeLocation]);

  const setManualLocation = useCallback(
    (location: HomeLocation) => {
      setError(null);
      setHomeLocation(location);
    },
    [setHomeLocation],
  );

  return {
    homeLocation,
    hydrated,
    bannerIgnored,
    ignoreBanner,
    clearHomeLocation,
    setCurrentLocationFromDevice,
    setManualLocation,
    resolving,
    error,
  };
}
