import { Badge, Panel } from "../../design";
import { HomeLocationForm } from "../network/components/HomeLocationForm";
import { useHomeLocation } from "../network/hooks/useHomeLocation";

/**
 * Home location for the Network map's arcs (UI-only setting stored via
 * `ui/src/features/network/store/homeLocationStore.ts`). "Use current
 * location" asks the OS location service through the native
 * `current_location` command (item 6-3); manual entry always works, even
 * where the OS service is unavailable or denied. The Network page offers
 * the same current-location action via its own banner.
 */
export function HomeLocationSection() {
  const {
    homeLocation,
    hydrated,
    clearHomeLocation,
    setCurrentLocationFromDevice,
    setManualLocation,
    resolving,
    error,
  } = useHomeLocation();

  return (
    <Panel title="Home location">
      <p className="au-settings-hint">
        Used to draw connection arcs on the Network page's map. "Use current location" asks your
        operating system's location service, which may use its own provider (for example Wi-Fi
        lookups); this app itself sends no data to any external service.
      </p>
      <div className="au-settings-field au-settings-field--row">
        {!hydrated ? (
          // Not yet known whether a location was previously saved (the
          // persisted store hasn't rehydrated) - "Not set" would be wrong
          // for anyone who already has one saved (this item's Outcome
          // notes), so show neither badge until it is.
          <Badge tone="neutral">Loading...</Badge>
        ) : homeLocation ? (
          <Badge tone="success">
            {homeLocation.lat.toFixed(3)}, {homeLocation.lon.toFixed(3)}
          </Badge>
        ) : (
          <Badge tone="neutral">Not set</Badge>
        )}
        <button
          type="button"
          disabled={resolving}
          onClick={() => void setCurrentLocationFromDevice()}
        >
          {resolving ? "Locating..." : "Use current location"}
        </button>
        {homeLocation && (
          <button type="button" onClick={clearHomeLocation}>
            Clear
          </button>
        )}
      </div>
      {error && (
        <p className="au-settings-error" role="alert">
          {error}
        </p>
      )}

      <HomeLocationForm setManualLocation={setManualLocation} />
    </Panel>
  );
}
