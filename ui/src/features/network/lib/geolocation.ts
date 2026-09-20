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

type AxisKind = "lat" | "lon";

/** Same numeric grammar the old decimal-only parser used - kept so plain
 * decimal input (including "+.5", "7.") still parses byte-for-byte the same. */
const NUM = "(?:\\d+(?:\\.\\d*)?|\\.\\d+)";
const HEMI = "[NSEW]";
const DEGREE_SYM = "(?:°|D)";
const MINUTE_SYM = "(?:'|′|M)";
const SECOND_SYM = "(?:\"|″|''|S)";

/** One coordinate axis: optional hemisphere letter before or after, optional
 * sign, degrees, optional degrees-decimal-minutes, optional
 * degrees-minutes-seconds. Symbol variants and interior whitespace are all
 * tolerated per-group so `47°36'22.3"N`, `47d36m22.3sN` and
 * `47° 36' 22.3" N` all match the same shape. */
const AXIS_SOURCE =
  `\\s*(${HEMI})?\\s*([+-])?\\s*(${NUM})\\s*${DEGREE_SYM}?` +
  `(?:\\s*(${NUM})\\s*${MINUTE_SYM}` +
  `(?:\\s*(${NUM})\\s*${SECOND_SYM})?)?` +
  `\\s*(${HEMI})?\\s*`;

/** Anchored at the start only - used to find where a pasted pair's first
 * coordinate ends, so its remainder can be treated as the second value. */
const AXIS_PREFIX = new RegExp(`^${AXIS_SOURCE}`, "i");
/** Anchored at both ends - used to validate a single axis in full. */
const AXIS_FULL = new RegExp(`^${AXIS_SOURCE}$`, "i");

const UNPARSEABLE =
  "could not be parsed. Use decimal degrees, degrees and decimal minutes, or degrees-minutes-seconds.";

/** DMS strings are usually copied as one string holding both axes. With two
 * separate inputs, a user pasting that string will drop it into the
 * Latitude box. If the Longitude box is still empty, detect a second value
 * trailing the first (after a comma or whitespace) and use it as the
 * longitude, rather than requiring the user to split the pair by hand. */
function trySplitPair(latText: string): [string, string] | null {
  const trimmed = latText.trim();
  const match = AXIS_PREFIX.exec(trimmed);
  if (!match) return null;
  const first = trimmed.slice(0, match[0].length).trim();
  const rest = trimmed.slice(match[0].length).replace(/^[,\s]+/, "");
  if (rest.trim() === "") return null;
  return [first, rest.trim()];
}

function parseAxisValue(
  text: string,
  kind: AxisKind,
  label: string,
  limit: number,
): number | string {
  const trimmed = text.trim();
  if (trimmed === "") return `${label} is required.`;

  const match = AXIS_FULL.exec(trimmed);
  if (!match) return `${label} ${UNPARSEABLE}`;

  const [, hemARaw, sign, degRaw, minRaw, secRaw, hemBRaw] = match;
  const hemA = hemARaw?.toUpperCase();
  const hemB = hemBRaw?.toUpperCase();
  if (hemA && hemB) return `${label} ${UNPARSEABLE}`;
  const hemisphere = hemA ?? hemB;

  if (hemisphere && sign) {
    return `${label} cannot have both a sign and a hemisphere letter.`;
  }
  if (hemisphere) {
    const allowed = kind === "lat" ? "NS" : "EW";
    if (!allowed.includes(hemisphere)) {
      return kind === "lat"
        ? `${label}'s hemisphere letter must be N or S.`
        : `${label}'s hemisphere letter must be E or W.`;
    }
  }

  const min = minRaw !== undefined ? Number(minRaw) : 0;
  if (minRaw !== undefined && (min < 0 || min >= 60)) {
    return `${label} minutes must be at least 0 and under 60.`;
  }
  const sec = secRaw !== undefined ? Number(secRaw) : 0;
  if (secRaw !== undefined && (sec < 0 || sec >= 60)) {
    return `${label} seconds must be at least 0 and under 60.`;
  }

  const magnitude = Number(degRaw) + min / 60 + sec / 3600;
  const negative = sign === "-" || hemisphere === "S" || hemisphere === "W";
  const value = negative ? -magnitude : magnitude;
  if (value < -limit || value > limit) return `${label} must be between -${limit} and ${limit}.`;
  return value;
}

/** Validates manual entry against one grammar covering decimal degrees
 * (`47.6062`), degrees and decimal minutes (`47° 36.372' N`) and
 * degrees-minutes-seconds (`47°36'22.3"N`), latitude -90..90, longitude
 * -180..180 (bounds inclusive). A hemisphere letter and a sign are mutually
 * exclusive; N/S is only valid on latitude, E/W only on longitude. */
export function parseCoordinates(latText: string, lonText: string): CoordinateParseResult {
  let latSource = latText;
  let lonSource = lonText;
  if (lonText.trim() === "") {
    const pair = trySplitPair(latText);
    if (pair) [latSource, lonSource] = pair;
  }

  const lat = parseAxisValue(latSource, "lat", "Latitude", 90);
  const lon = parseAxisValue(lonSource, "lon", "Longitude", 180);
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
