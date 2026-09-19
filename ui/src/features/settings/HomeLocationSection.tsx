import { useState, type FormEvent } from "react";

import { Badge, Panel } from "../../design";
import { useHomeLocation } from "../network/hooks/useHomeLocation";
import { parseCoordinates } from "../network/lib/geolocation";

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
    clearHomeLocation,
    setCurrentLocationFromDevice,
    setManualLocation,
    resolving,
    error,
  } = useHomeLocation();

  const [latText, setLatText] = useState("");
  const [lonText, setLonText] = useState("");
  const [manualErrors, setManualErrors] = useState<{ lat?: string; lon?: string }>({});

  const submitManual = (event: FormEvent) => {
    event.preventDefault();
    const parsed = parseCoordinates(latText, lonText);
    if (!parsed.ok) {
      setManualErrors(parsed.errors);
      return;
    }
    setManualErrors({});
    setManualLocation(parsed.location);
    setLatText("");
    setLonText("");
  };

  return (
    <Panel title="Home location">
      <p className="au-settings-hint">
        Used to draw connection arcs on the Network page's map. "Use current location" asks your
        operating system's location service, which may use its own provider (for example Wi-Fi
        lookups); this app itself sends no data to any external service.
      </p>
      <div className="au-settings-field au-settings-field--row">
        {homeLocation ? (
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

      <form className="au-settings-field" onSubmit={submitManual} noValidate>
        <label htmlFor="home-location-lat">Enter coordinates manually (decimal degrees)</label>
        <div className="au-settings-field--row">
          <input
            id="home-location-lat"
            aria-label="Latitude"
            inputMode="decimal"
            placeholder="Latitude (-90 to 90)"
            value={latText}
            aria-invalid={manualErrors.lat ? true : undefined}
            onChange={(e) => setLatText(e.target.value)}
          />
          <input
            id="home-location-lon"
            aria-label="Longitude"
            inputMode="decimal"
            placeholder="Longitude (-180 to 180)"
            value={lonText}
            aria-invalid={manualErrors.lon ? true : undefined}
            onChange={(e) => setLonText(e.target.value)}
          />
          <button type="submit">Set location</button>
        </div>
        {manualErrors.lat && <p className="au-settings-error">{manualErrors.lat}</p>}
        {manualErrors.lon && <p className="au-settings-error">{manualErrors.lon}</p>}
      </form>
    </Panel>
  );
}
