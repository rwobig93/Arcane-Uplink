import { useCallback, useState } from "react";

import { resolveCurrentLocation } from "../lib/geolocation";
import { useHomeLocationStore, type HomeLocation } from "../store/homeLocationStore";

export interface UseHomeLocationResult {
  homeLocation: HomeLocation | null;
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
    bannerIgnored,
    ignoreBanner,
    clearHomeLocation,
    setCurrentLocationFromDevice,
    setManualLocation,
    resolving,
    error,
  };
}
