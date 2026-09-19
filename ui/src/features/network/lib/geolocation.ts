import { invoke } from "@tauri-apps/api/core";

import type { HomeLocation } from "../store/homeLocationStore";

/**
 * Current location via the native OS location service (item 6-3): the
 * `current_location` Tauri command in `ui/src-tauri/src/geolocation/`
 * (WinRT Geolocator on Windows, GeoClue2 on Linux). The WebView's own
 * `navigator.geolocation` is not used - it hangs on WebView2 (no permission
 * handler) and is auto-denied on WebKitGTK. There is deliberately no
 * IP-geolocation fallback.
 */

export type GeolocationResolution =
  { status: "ok"; location: HomeLocation } | { status: "error"; message: string };

/** Serialised `Position` from the Rust command. */
interface NativePosition {
  lat: number;
  lon: number;
  accuracyM: number | null;
}

type ErrorPlatform = "windows" | "linux" | "other";

/** Serialised `LocationError` from the Rust command. */
export type LocationError =
  | { kind: "permissionDenied"; platform: ErrorPlatform }
  | { kind: "servicesOff"; platform: ErrorPlatform }
  | { kind: "timeout"; seconds: number }
  | { kind: "unsupported"; detail: string }
  | { kind: "failed"; detail: string };

const LOCATION_ERROR_KINDS = new Set<string>([
  "permissionDenied",
  "servicesOff",
  "timeout",
  "unsupported",
  "failed",
]);

function isLocationError(value: unknown): value is LocationError {
  return (
    typeof value === "object" &&
    value !== null &&
    "kind" in value &&
    typeof value.kind === "string" &&
    LOCATION_ERROR_KINDS.has(value.kind)
  );
}

/** User-facing text for a failed `current_location` call. Accepts anything
 * the invoke promise can reject with (typed error, string, Error). */
export function locationErrorMessage(error: unknown): string {
  if (!isLocationError(error)) {
    const detail = error instanceof Error ? error.message : typeof error === "string" ? error : "";
    return `Could not determine your current position${detail ? `: ${detail}` : "."}`;
  }
  switch (error.kind) {
    case "permissionDenied":
      return error.platform === "windows"
        ? "Windows denied location access. Open Settings > Privacy & security > Location, turn on " +
            '"Let apps access your location" and "Let desktop apps access your location", then ' +
            "try again - or enter coordinates manually below."
        : "Location access was denied. Allow this app in your desktop's location settings " +
            "(GeoClue), then try again - or enter coordinates manually below.";
    case "servicesOff":
      return error.platform === "windows"
        ? "Location services are turned off. Turn on Settings > Privacy & security > Location > " +
            '"Location services", then try again - or enter coordinates manually below.'
        : "Location services are turned off. Turn them on in your desktop's privacy settings " +
            "(e.g. GNOME Settings > Privacy > Location Services), then try again - or enter " +
            "coordinates manually below.";
    case "timeout":
      return (
        `Timed out after ${error.seconds}s waiting for your position. Try again, or enter ` +
        "coordinates manually below."
      );
    case "unsupported":
      return `Current location is not available on this system: ${error.detail} Enter coordinates manually below.`;
    case "failed":
      return `Could not determine your current position: ${error.detail}`;
  }
}

/** Asks the OS for the current position. Never rejects. */
export async function resolveCurrentLocation(): Promise<GeolocationResolution> {
  try {
    const position = await invoke<NativePosition | null | undefined>("current_location");
    if (!position || !Number.isFinite(position.lat) || !Number.isFinite(position.lon)) {
      return {
        status: "error",
        message: locationErrorMessage("the location service returned no coordinates."),
      };
    }
    return { status: "ok", location: { lat: position.lat, lon: position.lon } };
  } catch (error) {
    return { status: "error", message: locationErrorMessage(error) };
  }
}

export type CoordinateParseResult =
  { ok: true; location: HomeLocation } | { ok: false; errors: { lat?: string; lon?: string } };

const DECIMAL = /^[+-]?(\d+(\.\d*)?|\.\d+)$/;

function parseAxis(text: string, label: string, limit: number): number | string {
  const trimmed = text.trim();
  if (trimmed === "") return `${label} is required.`;
  if (!DECIMAL.test(trimmed)) return `${label} must be a decimal number.`;
  const value = Number(trimmed);
  if (value < -limit || value > limit) return `${label} must be between -${limit} and ${limit}.`;
  return value;
}

/** Validates manual entry: decimal degrees, latitude -90..90, longitude
 * -180..180 (bounds inclusive). */
export function parseCoordinates(latText: string, lonText: string): CoordinateParseResult {
  const lat = parseAxis(latText, "Latitude", 90);
  const lon = parseAxis(lonText, "Longitude", 180);
  if (typeof lat === "number" && typeof lon === "number") {
    return { ok: true, location: { lat, lon } };
  }
  return {
    ok: false,
    errors: {
      ...(typeof lat === "string" ? { lat } : {}),
      ...(typeof lon === "string" ? { lon } : {}),
    },
  };
}
