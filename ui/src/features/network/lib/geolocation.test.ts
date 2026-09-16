import { afterEach, describe, expect, it, vi } from "vitest";

import { resolveCurrentLocation } from "./geolocation";

function mockGeolocation(impl: (success: PositionCallback, error?: PositionErrorCallback) => void) {
  Object.defineProperty(navigator, "geolocation", {
    configurable: true,
    value: { getCurrentPosition: vi.fn(impl) },
  });
}

afterEach(() => {
  // @ts-expect-error - deleting the test's stub so each test starts clean
  delete navigator.geolocation;
});

describe("resolveCurrentLocation", () => {
  it("resolves ok with lat/lon on success", async () => {
    mockGeolocation((success) => {
      success({
        coords: { latitude: 51.5, longitude: -0.12 },
      } as GeolocationPosition);
    });
    await expect(resolveCurrentLocation()).resolves.toEqual({
      status: "ok",
      location: { lat: 51.5, lon: -0.12 },
    });
  });

  it("reports a clear message when permission is denied", async () => {
    mockGeolocation((_success, error) => {
      error?.({
        code: 1,
        PERMISSION_DENIED: 1,
        POSITION_UNAVAILABLE: 2,
        TIMEOUT: 3,
      } as GeolocationPositionError);
    });
    const result = await resolveCurrentLocation();
    expect(result.status).toBe("error");
    if (result.status === "error") {
      expect(result.message).toMatch(/denied/i);
    }
  });

  it("reports a clear message when position is unavailable", async () => {
    mockGeolocation((_success, error) => {
      error?.({
        code: 2,
        PERMISSION_DENIED: 1,
        POSITION_UNAVAILABLE: 2,
        TIMEOUT: 3,
      } as GeolocationPositionError);
    });
    const result = await resolveCurrentLocation();
    expect(result.status).toBe("error");
    if (result.status === "error") {
      expect(result.message).toMatch(/could not be determined/i);
    }
  });

  it("reports unavailable when the WebView has no geolocation API at all", async () => {
    // @ts-expect-error - simulating an environment without navigator.geolocation
    delete navigator.geolocation;
    const result = await resolveCurrentLocation();
    expect(result).toEqual({
      status: "unavailable",
      message: expect.stringContaining("not available"),
    });
  });
});
