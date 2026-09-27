import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { mockIPC } from "@tauri-apps/api/mocks";
import { beforeEach, describe, expect, it } from "vitest";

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
