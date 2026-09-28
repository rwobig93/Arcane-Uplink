import { Badge, Panel } from "../../../design";
import { useHomeLocation } from "../hooks/useHomeLocation";
import { HomeLocationForm } from "./HomeLocationForm";

/**
 * "No home location set" banner (plan's Home location decision): shown at
 * the top of the Network page whenever no home location was ever set and
 * the user hasn't ignored it. "Ignore" persists and hides the banner;
 * Settings still allows setting it later.
 *
 * The manual latitude/longitude form (19-2) only appears once a "Set
 * current location" attempt has actually failed, rather than always or
 * behind a separate toggle: `locationErrorMessage` (`../lib/geolocation.ts`)
 * tells the user to "enter coordinates manually below", and showing the
 * form directly below that error is what makes the sentence literally true
 * with no extra affordance to discover. It also keeps the banner's default
 * state - the common case, since most users' OS location just works - a
 * compact two-button prompt instead of a five-field form.
 */
export function HomeLocationBanner() {
  const {
    homeLocation,
    hydrated,
    bannerIgnored,
    ignoreBanner,
    setCurrentLocationFromDevice,
    setManualLocation,
    resolving,
    error,
  } = useHomeLocation();

  // `homeLocation` reads `null` both before the persisted store has
  // rehydrated and once it has and genuinely found nothing (`useHomeLocation`
  // above) - deciding "no home location" on the former would show this
  // prompt every startup even when one was already saved (this item's
  // Outcome notes).
  if (!hydrated || homeLocation || bannerIgnored) return null;

  return (
    <Panel title="No home location set" className="au-network__home-banner">
      <p>
        Set a home location to draw connection arcs on the map. Without one, the map still shows
        endpoints, just without arcs.
      </p>
      <div className="au-network__home-banner-actions">
        <button
          type="button"
          disabled={resolving}
          onClick={() => void setCurrentLocationFromDevice()}
        >
          {resolving ? "Locating..." : "Set current location"}
        </button>
        <button type="button" onClick={ignoreBanner}>
          Ignore
        </button>
      </div>
      {error && (
        <>
          <Badge tone="danger">{error}</Badge>
          <HomeLocationForm
            setManualLocation={setManualLocation}
            className="au-network__home-banner-form"
          />
        </>
      )}
    </Panel>
  );
}
