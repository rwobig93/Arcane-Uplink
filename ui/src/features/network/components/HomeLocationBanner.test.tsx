import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ThemeProvider } from "../../../design";
import { useHomeLocationStore } from "../store/homeLocationStore";
import { HomeLocationBanner } from "./HomeLocationBanner";

const STORAGE_KEY = "arcane-uplink-network-home-location";

function renderBanner() {
  return render(
    <ThemeProvider>
      <HomeLocationBanner />
    </ThemeProvider>,
  );
}

function mockCurrentLocationSuccess(lat: number, lon: number) {
  mockIPC((cmd) => (cmd === "current_location" ? { lat, lon, accuracyM: null } : undefined));
}

function mockCurrentLocationDenied() {
  mockIPC((cmd) =>
    cmd === "current_location"
      ? Promise.reject({ kind: "permissionDenied", platform: "windows" })
      : undefined,
  );
}

beforeEach(() => {
  useHomeLocationStore.setState({ homeLocation: null, bannerIgnored: false });
  window.localStorage.clear();
});

describe("HomeLocationBanner", () => {
  it("is shown when no home location has ever been set", () => {
    renderBanner();
    expect(screen.getByText("No home location set")).toBeInTheDocument();
  });

  it("is hidden once a home location is set (current-location success path)", async () => {
    mockCurrentLocationSuccess(1, 2);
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
    mockCurrentLocationDenied();
    renderBanner();
    fireEvent.click(screen.getByRole("button", { name: "Set current location" }));
    await waitFor(() => expect(screen.getByText(/denied/i)).toBeInTheDocument());
    expect(useHomeLocationStore.getState().homeLocation).toBeNull();
  });

  it("does not show the manual entry form before a location attempt", () => {
    renderBanner();
    expect(screen.queryByLabelText("Latitude")).not.toBeInTheDocument();
  });

  it("shows the manual entry form once an attempt fails, and submitting valid coordinates sets the home location", async () => {
    mockCurrentLocationDenied();
    renderBanner();
    fireEvent.click(screen.getByRole("button", { name: "Set current location" }));
    await waitFor(() => expect(screen.getByLabelText("Latitude")).toBeInTheDocument());

    fireEvent.change(screen.getByLabelText("Latitude"), { target: { value: "48.8566" } });
    fireEvent.change(screen.getByLabelText("Longitude"), { target: { value: "2.3522" } });
    fireEvent.click(screen.getByRole("button", { name: "Set location" }));

    expect(useHomeLocationStore.getState().homeLocation).toEqual({ lat: 48.8566, lon: 2.3522 });
    expect(screen.queryByText("No home location set")).not.toBeInTheDocument();
  });

  it("refuses invalid manual entry in the banner and does not set a location", async () => {
    mockCurrentLocationDenied();
    renderBanner();
    fireEvent.click(screen.getByRole("button", { name: "Set current location" }));
    await waitFor(() => expect(screen.getByLabelText("Latitude")).toBeInTheDocument());

    fireEvent.change(screen.getByLabelText("Latitude"), { target: { value: "95" } });
    fireEvent.change(screen.getByLabelText("Longitude"), { target: { value: "-200" } });
    fireEvent.click(screen.getByRole("button", { name: "Set location" }));

    expect(screen.getByText("Latitude must be between -90 and 90.")).toBeInTheDocument();
    expect(useHomeLocationStore.getState().homeLocation).toBeNull();
  });
});

/**
 * 20-3: home location asked again on every startup. These use a fresh
 * module graph per test (`vi.resetModules` + dynamic `import`) rather than
 * `useHomeLocationStore.setState` above, so the persisted value actually
 * goes through `zustand/persist`'s real rehydration path instead of being
 * injected directly into the already-hydrated singleton the rest of this
 * file shares.
 */
describe("HomeLocationBanner rehydration (20-3)", () => {
  beforeEach(() => {
    // The rest of this file statically imports `HomeLocationBanner` (and
    // transitively `homeLocationStore`) at file load, so without this reset
    // the dynamic `import()`s below would resolve to that already-hydrated
    // singleton instead of re-running rehydration against the localStorage
    // this describe block seeds per test.
    vi.resetModules();
  });

  afterEach(() => {
    vi.restoreAllMocks();
    vi.resetModules();
  });

  it("stays hidden across a simulated restart when a location was already saved", async () => {
    window.localStorage.setItem(
      STORAGE_KEY,
      JSON.stringify({
        state: { homeLocation: { lat: 10, lon: 20 }, bannerIgnored: false },
        version: 0,
      }),
    );

    const [{ HomeLocationBanner: FreshBanner }, { ThemeProvider: FreshThemeProvider }] =
      await Promise.all([import("./HomeLocationBanner"), import("../../../design")]);

    render(
      <FreshThemeProvider>
        <FreshBanner />
      </FreshThemeProvider>,
    );

    expect(screen.queryByText("No home location set")).not.toBeInTheDocument();
  });

  it("does not claim 'no home location' while rehydration is still pending on a slow storage read", async () => {
    window.localStorage.setItem(
      STORAGE_KEY,
      JSON.stringify({
        state: { homeLocation: { lat: 10, lon: 20 }, bannerIgnored: false },
        version: 0,
      }),
    );

    // Force a genuinely async localStorage read - zustand's persist storage
    // adapter already supports this (`createJSONStorage`'s `instanceof
    // Promise` branch) - so the component's first render happens before
    // rehydration completes, the way it can on a real WebView2 profile
    // rather than jsdom's effectively-instant in-memory storage.
    let releaseRead: (() => void) | undefined;
    const realGetItem = Storage.prototype.getItem;
    vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (
      this: Storage,
      key: string,
    ) {
      const value: string | null = realGetItem.call(this, key);
      if (key !== STORAGE_KEY) return value;
      return new Promise<string | null>((resolve) => {
        releaseRead = () => resolve(value);
      }) as unknown as string;
    });

    const [{ HomeLocationBanner: FreshBanner }, { ThemeProvider: FreshThemeProvider }] =
      await Promise.all([import("./HomeLocationBanner"), import("../../../design")]);

    render(
      <FreshThemeProvider>
        <FreshBanner />
      </FreshThemeProvider>,
    );

    // Rehydration is still pending here: must not render the "no home
    // location" prompt on the strength of the not-yet-rehydrated `null`.
    expect(screen.queryByText("No home location set")).not.toBeInTheDocument();

    releaseRead?.();
    await waitFor(() => expect(screen.queryByText("No home location set")).not.toBeInTheDocument());
  });
});
