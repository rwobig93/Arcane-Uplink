import { mockIPC } from "@tauri-apps/api/mocks";
import { describe, expect, it } from "vitest";

import {
  locationErrorMessage,
  parseCoordinates,
  resolveCurrentLocation,
  type LocationError,
} from "./geolocation";

function mockCurrentLocation(reply: () => unknown) {
  mockIPC((cmd) => (cmd === "current_location" ? reply() : undefined));
}

describe("resolveCurrentLocation", () => {
  it("calls the native current_location command and returns lat/lon", async () => {
    const calls: string[] = [];
    mockIPC((cmd) => {
      calls.push(cmd);
      return cmd === "current_location" ? { lat: 51.5, lon: -0.12, accuracyM: 30 } : undefined;
    });
    await expect(resolveCurrentLocation()).resolves.toEqual({
      status: "ok",
      location: { lat: 51.5, lon: -0.12 },
    });
    expect(calls).toEqual(["current_location"]);
  });

  it("turns a typed rejection into its user-facing message", async () => {
    mockCurrentLocation(() => Promise.reject({ kind: "timeout", seconds: 15 }));
    await expect(resolveCurrentLocation()).resolves.toEqual({
      status: "error",
      message: expect.stringContaining("Timed out after 15s"),
    });
  });

  it("fails loud on a malformed reply instead of storing NaN", async () => {
    mockCurrentLocation(() => ({ lat: Number.NaN, lon: 1 }));
    const result = await resolveCurrentLocation();
    expect(result).toEqual({ status: "error", message: expect.stringMatching(/no coordinates/) });
  });
});

describe("locationErrorMessage", () => {
  const cases: [LocationError, RegExp][] = [
    [{ kind: "permissionDenied", platform: "windows" }, /Let desktop apps access your location/],
    [{ kind: "permissionDenied", platform: "linux" }, /denied.*GeoClue/],
    [
      { kind: "servicesOff", platform: "windows" },
      /Location services are turned off.*"Location services"/,
    ],
    [{ kind: "servicesOff", platform: "linux" }, /Location services are turned off.*GNOME/],
    [{ kind: "timeout", seconds: 15 }, /Timed out after 15s/],
    [
      { kind: "unsupported", detail: "GeoClue2 is not installed or not running on this system." },
      /not available on this system: GeoClue2 is not installed/,
    ],
    [{ kind: "failed", detail: "boom" }, /Could not determine your current position: boom/],
  ];

  it.each(cases)("maps %o to its message", (error, expected) => {
    expect(locationErrorMessage(error)).toMatch(expected);
  });

  it("points every recoverable error at manual entry", () => {
    for (const [error] of cases.filter(([e]) => e.kind !== "failed")) {
      expect(locationErrorMessage(error)).toMatch(/manually/);
    }
  });

  it("handles untyped rejections", () => {
    expect(locationErrorMessage("ipc down")).toBe(
      "Could not determine your current position: ipc down",
    );
    expect(locationErrorMessage(new Error("x"))).toBe(
      "Could not determine your current position: x",
    );
    expect(locationErrorMessage({ kind: "nonsense" })).toBe(
      "Could not determine your current position.",
    );
  });
});

describe("parseCoordinates", () => {
  it("accepts in-range decimal degrees including the bounds", () => {
    expect(parseCoordinates(" 51.5 ", "-0.12")).toEqual({
      ok: true,
      location: { lat: 51.5, lon: -0.12 },
    });
    expect(parseCoordinates("90", "180")).toEqual({ ok: true, location: { lat: 90, lon: 180 } });
    expect(parseCoordinates("-90", "-180")).toEqual({
      ok: true,
      location: { lat: -90, lon: -180 },
    });
    expect(parseCoordinates("+.5", "7.")).toEqual({ ok: true, location: { lat: 0.5, lon: 7 } });
  });

  it("rejects latitude outside -90..90", () => {
    expect(parseCoordinates("90.0001", "0")).toEqual({
      ok: false,
      errors: { lat: "Latitude must be between -90 and 90." },
    });
    expect(parseCoordinates("-91", "0")).toEqual({
      ok: false,
      errors: { lat: "Latitude must be between -90 and 90." },
    });
  });

  it("rejects longitude outside -180..180", () => {
    expect(parseCoordinates("0", "180.5")).toEqual({
      ok: false,
      errors: { lon: "Longitude must be between -180 and 180." },
    });
    expect(parseCoordinates("0", "-181")).toEqual({
      ok: false,
      errors: { lon: "Longitude must be between -180 and 180." },
    });
  });

  it("rejects empty and non-decimal input for each axis independently", () => {
    expect(parseCoordinates("", "abc")).toEqual({
      ok: false,
      errors: {
        lat: "Latitude is required.",
        lon: "Longitude could not be parsed. Use decimal degrees, degrees and decimal minutes, or degrees-minutes-seconds.",
      },
    });
    for (const bad of ["1e2", "0x10", "Infinity", "NaN", "1,5", "--1"]) {
      expect(parseCoordinates(bad, "0")).toEqual({
        ok: false,
        errors: {
          lat: "Latitude could not be parsed. Use decimal degrees, degrees and decimal minutes, or degrees-minutes-seconds.",
        },
      });
    }
  });

  it("rejects a bare word the same way as other unparseable input", () => {
    expect(parseCoordinates("banana", "47")).toEqual({
      ok: false,
      errors: {
        lat: "Latitude could not be parsed. Use decimal degrees, degrees and decimal minutes, or degrees-minutes-seconds.",
      },
    });
  });

  it("parses degrees-decimal-minutes, including a southern and a western coordinate", () => {
    expect(parseCoordinates("47° 36.372' N", "122° 19.926' W")).toEqual({
      ok: true,
      location: { lat: expect.closeTo(47.6062, 3), lon: expect.closeTo(-122.3321, 3) },
    });
    expect(parseCoordinates("47° 36.372' S", "122° 19.926' E")).toEqual({
      ok: true,
      location: { lat: expect.closeTo(-47.6062, 3), lon: expect.closeTo(122.3321, 3) },
    });
  });

  it("parses degrees-minutes-seconds, including a southern and a western coordinate", () => {
    expect(parseCoordinates(`47°36'22.3"N`, `122°19'55.6"W`)).toEqual({
      ok: true,
      location: { lat: expect.closeTo(47.6062, 3), lon: expect.closeTo(-122.3321, 3) },
    });
    expect(parseCoordinates(`47°36'22.3"S`, `122°19'55.6"E`)).toEqual({
      ok: true,
      location: { lat: expect.closeTo(-47.6062, 3), lon: expect.closeTo(122.3321, 3) },
    });
  });

  it("treats symbol and spacing variants of the same coordinate as equal", () => {
    const variants = [
      `47°36'22.3"N`,
      "47° 36' 22.3\" N",
      "47d36m22.3sN",
      "47°36′22.3″N",
      "47°36' 22.3''N",
      "N47°36'22.3\"",
    ];
    const values = variants.map((text) => {
      const result = parseCoordinates(text, "0");
      if (!result.ok)
        throw new Error(`expected ${text} to parse, got ${JSON.stringify(result.errors)}`);
      return result.location.lat;
    });
    for (const value of values) {
      expect(value).toBeCloseTo(values[0], 3);
    }
  });

  it("accepts the hemisphere letter before or after the number", () => {
    expect(parseCoordinates("N47.6062", "W122.3321")).toEqual({
      ok: true,
      location: { lat: expect.closeTo(47.6062, 3), lon: expect.closeTo(-122.3321, 3) },
    });
    expect(parseCoordinates("47.6062N", "122.3321W")).toEqual({
      ok: true,
      location: { lat: expect.closeTo(47.6062, 3), lon: expect.closeTo(-122.3321, 3) },
    });
  });

  it("splits a full pair pasted into the latitude field when longitude is empty", () => {
    expect(parseCoordinates("47.6062, -122.3321", "")).toEqual({
      ok: true,
      location: { lat: 47.6062, lon: -122.3321 },
    });
    expect(parseCoordinates(`47° 36.372' N, 122° 19.926' W`, "")).toEqual({
      ok: true,
      location: { lat: expect.closeTo(47.6062, 3), lon: expect.closeTo(-122.3321, 3) },
    });
    expect(parseCoordinates(`47°36'22.3"N 122°19'55.6"W`, "")).toEqual({
      ok: true,
      location: { lat: expect.closeTo(47.6062, 3), lon: expect.closeTo(-122.3321, 3) },
    });
  });

  it("does not split a pasted pair when the longitude field already has a value", () => {
    const result = parseCoordinates("47.6062, -122.3321", "5");
    expect(result.ok).toBe(false);
  });

  it("rejects a sign and a hemisphere letter together", () => {
    expect(parseCoordinates("-47° N", "0")).toEqual({
      ok: false,
      errors: { lat: "Latitude cannot have both a sign and a hemisphere letter." },
    });
  });

  it("rejects N/S on a longitude and E/W on a latitude", () => {
    expect(parseCoordinates("0", "122° 19.926' N")).toEqual({
      ok: false,
      errors: { lon: "Longitude's hemisphere letter must be E or W." },
    });
    expect(parseCoordinates("47° 36.372' E", "0")).toEqual({
      ok: false,
      errors: { lat: "Latitude's hemisphere letter must be N or S." },
    });
  });

  it("rejects minutes or seconds of 60", () => {
    expect(parseCoordinates("47° 60.0' N", "0")).toEqual({
      ok: false,
      errors: { lat: "Latitude minutes must be at least 0 and under 60." },
    });
    expect(parseCoordinates(`47°36'60"N`, "0")).toEqual({
      ok: false,
      errors: { lat: "Latitude seconds must be at least 0 and under 60." },
    });
  });

  it("rejects out-of-range DMS the same as out-of-range decimal", () => {
    expect(parseCoordinates(`90°6'0"N`, "0")).toEqual({
      ok: false,
      errors: { lat: "Latitude must be between -90 and 90." },
    });
  });
});
