import { useId, useState, type FormEvent } from "react";

import { parseCoordinates } from "../lib/geolocation";
import type { HomeLocation } from "../store/homeLocationStore";
import "./homeLocationForm.css";

export interface HomeLocationFormProps {
  /** Sets an already-validated, manually entered location - typically
   * `useHomeLocation().setManualLocation`. */
  setManualLocation: (location: HomeLocation) => void;
  className?: string;
}

/**
 * Shared latitude/longitude manual entry form behind the "enter coordinates
 * manually" promise made by `locationErrorMessage` (`../lib/geolocation.ts`).
 * Extracted from `HomeLocationSection` (Settings) so `HomeLocationBanner`
 * (Network page) can make that same promise true where it previously had no
 * form at all (19-2). `setManualLocation`/`parseCoordinates` already handle
 * decimal, degrees-minutes and DMS input - this component is UI only.
 */
export function HomeLocationForm({ setManualLocation, className }: HomeLocationFormProps) {
  const latId = useId();
  const lonId = useId();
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
    // Show the converted decimal value back in place (rather than clearing
    // the inputs) so a user who typed degrees-minutes or DMS - or pasted a
    // whole pair into the Latitude field - can confirm where it landed.
    setLatText(parsed.location.lat.toFixed(6));
    setLonText(parsed.location.lon.toFixed(6));
  };

  return (
    <form
      className={["au-home-location-form", className].filter(Boolean).join(" ")}
      onSubmit={submitManual}
      noValidate
    >
      <label htmlFor={latId}>
        Enter coordinates manually (decimal degrees, degrees-minutes, or degrees-minutes-seconds)
      </label>
      <div className="au-home-location-form__row">
        <input
          id={latId}
          aria-label="Latitude"
          placeholder={`Latitude, e.g. 47.6062 or 47°36′22.3″N`}
          value={latText}
          aria-invalid={manualErrors.lat ? true : undefined}
          onChange={(e) => setLatText(e.target.value)}
        />
        <input
          id={lonId}
          aria-label="Longitude"
          placeholder={`Longitude, e.g. -122.3321 or 122°19′55.6″W`}
          value={lonText}
          aria-invalid={manualErrors.lon ? true : undefined}
          onChange={(e) => setLonText(e.target.value)}
        />
        <button type="submit">Set location</button>
      </div>
      {manualErrors.lat && <p className="au-home-location-form__error">{manualErrors.lat}</p>}
      {manualErrors.lon && <p className="au-home-location-form__error">{manualErrors.lon}</p>}
    </form>
  );
}
