import type { HomeLocation } from "../store/homeLocationStore";

export type GeolocationResolution =
  | { status: "ok"; location: HomeLocation }
  | { status: "unavailable"; message: string }
  | { status: "error"; message: string };

/**
 * Resolves the current position via the WebView's own `navigator.geolocation`
 * - per the plan's "Home location" decision, no Tauri geolocation plugin/
 * capability is added (this item may not edit `ui/src-tauri/**`); this is
 * the plain Web API, which both WebView2 (Windows) and WebKitGTK (Linux)
 * expose (see this item's Outcome notes for the researched platform
 * caveats - notably WebKitGTK's webview-level permission prompt has been
 * reported to auto-deny, so `PERMISSION_DENIED` there is a known
 * environment limitation rather than a bug to fix here).
 */
export function resolveCurrentLocation(): Promise<GeolocationResolution> {
  if (typeof navigator === "undefined" || !navigator.geolocation) {
    return Promise.resolve({
      status: "unavailable",
      message:
        "Geolocation is not available in this window - your OS/WebView build may not support it.",
    });
  }

  return new Promise((resolve) => {
    navigator.geolocation.getCurrentPosition(
      (position) => {
        resolve({
          status: "ok",
          location: { lat: position.coords.latitude, lon: position.coords.longitude },
        });
      },
      (error) => {
        resolve({ status: "error", message: geolocationErrorMessage(error) });
      },
      { enableHighAccuracy: false, timeout: 10_000, maximumAge: 60_000 },
    );
  });
}

function geolocationErrorMessage(error: GeolocationPositionError): string {
  switch (error.code) {
    case error.PERMISSION_DENIED:
      return (
        "Location access was denied. Allow location access for this app in your OS privacy " +
        "settings (and, if prompted, in the app window itself) and try again - on some Linux " +
        "desktops the WebView denies this prompt automatically, which is a known platform " +
        "limitation rather than something this app can override."
      );
    case error.POSITION_UNAVAILABLE:
      return "Your current position could not be determined. Check that location services are enabled.";
    case error.TIMEOUT:
      return "Timed out waiting for your current position. Try again.";
    default:
      return error.message || "Could not determine your current position.";
  }
}
