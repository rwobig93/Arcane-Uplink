import { Badge, Panel } from "../../../design";
import { useHomeLocation } from "../hooks/useHomeLocation";

/**
 * "No home location set" banner (plan's Home location decision): shown at
 * the top of the Network page whenever no home location was ever set and
 * the user hasn't ignored it. "Ignore" persists and hides the banner;
 * Settings still allows setting it later.
 */
export function HomeLocationBanner() {
  const {
    homeLocation,
    bannerIgnored,
    ignoreBanner,
    setCurrentLocationFromDevice,
    resolving,
    error,
  } = useHomeLocation();

  if (homeLocation || bannerIgnored) return null;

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
      {error && <Badge tone="danger">{error}</Badge>}
    </Panel>
  );
}
