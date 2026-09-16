import { Badge, Panel } from "../../design";
import { useHomeLocation } from "../network/hooks/useHomeLocation";

/**
 * Home location for the Network map's arcs (item 3-3's "Home location"
 * decision: UI-only setting, no backend change, stored via
 * `ui/src/features/network/store/homeLocationStore.ts`). The Network page
 * offers the same "use current location" action via its own banner when no
 * home location has ever been set; this section is the always-available
 * place to set/clear it and see the current value.
 */
export function HomeLocationSection() {
  const { homeLocation, clearHomeLocation, setCurrentLocationFromDevice, resolving, error } =
    useHomeLocation();

  return (
    <Panel title="Home location">
      <p className="au-settings-hint">
        Used to draw connection arcs on the Network page's map. Resolved via this window's own
        location permission - no data is sent to any external service.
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
      {error && <p className="au-settings-error">{error}</p>}
    </Panel>
  );
}
