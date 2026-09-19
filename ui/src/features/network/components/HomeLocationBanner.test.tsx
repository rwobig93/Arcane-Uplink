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
});
