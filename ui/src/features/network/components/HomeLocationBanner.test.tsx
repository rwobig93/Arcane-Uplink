import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ThemeProvider } from "../../../design";
import { useHomeLocationStore } from "../store/homeLocationStore";
import { HomeLocationBanner } from "./HomeLocationBanner";

function renderBanner() {
  return render(
    <ThemeProvider>
      <HomeLocationBanner />
    </ThemeProvider>,
  );
}

function mockGeolocationSuccess(lat: number, lon: number) {
  Object.defineProperty(navigator, "geolocation", {
    configurable: true,
    value: {
      getCurrentPosition: vi.fn((success: PositionCallback) => {
        success({ coords: { latitude: lat, longitude: lon } } as GeolocationPosition);
      }),
    },
  });
}

function mockGeolocationDenied() {
  Object.defineProperty(navigator, "geolocation", {
    configurable: true,
    value: {
      getCurrentPosition: vi.fn((_success: PositionCallback, error?: PositionErrorCallback) => {
        error?.({
          code: 1,
          PERMISSION_DENIED: 1,
          POSITION_UNAVAILABLE: 2,
          TIMEOUT: 3,
        } as GeolocationPositionError);
      }),
    },
  });
}

beforeEach(() => {
  useHomeLocationStore.setState({ homeLocation: null, bannerIgnored: false });
  window.localStorage.clear();
});

afterEach(() => {
  // @ts-expect-error - clean up the per-test geolocation stub
  delete navigator.geolocation;
});

describe("HomeLocationBanner", () => {
  it("is shown when no home location has ever been set", () => {
    renderBanner();
    expect(screen.getByText("No home location set")).toBeInTheDocument();
  });

  it("is hidden once a home location is set (current-location success path)", async () => {
    mockGeolocationSuccess(1, 2);
    renderBanner();
    fireEvent.click(screen.getByRole("button", { name: "Set current location" }));
    await waitFor(() => expect(screen.queryByText("No home location set")).not.toBeInTheDocument());
    expect(useHomeLocationStore.getState().homeLocation).toEqual({ lat: 1, lon: 2 });
  });

  it("hides and persists when ignored", () => {
    const { unmount } = renderBanner();
    fireEvent.click(screen.getByRole("button", { name: "Ignore" }));
    expect(screen.queryByText("No home location set")).not.toBeInTheDocument();
    expect(useHomeLocationStore.getState().bannerIgnored).toBe(true);
    unmount();

    // Persistence: a freshly mounted banner instance also stays hidden.
    renderBanner();
    expect(screen.queryByText("No home location set")).not.toBeInTheDocument();
  });

  it("shows a clear error message on the current-location error path (denied)", async () => {
    mockGeolocationDenied();
    renderBanner();
    fireEvent.click(screen.getByRole("button", { name: "Set current location" }));
    await waitFor(() => expect(screen.getByText(/denied/i)).toBeInTheDocument());
    expect(useHomeLocationStore.getState().homeLocation).toBeNull();
  });
});
