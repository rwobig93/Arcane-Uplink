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
      errors: { lat: "Latitude is required.", lon: "Longitude must be a decimal number." },
    });
    for (const bad of ["1e2", "0x10", "Infinity", "NaN", "1,5", "--1"]) {
      expect(parseCoordinates(bad, "0")).toEqual({
        ok: false,
        errors: { lat: "Latitude must be a decimal number." },
      });
    }
  });
});
