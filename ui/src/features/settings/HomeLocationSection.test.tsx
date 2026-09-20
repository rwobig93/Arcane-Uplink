import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { mockIPC } from "@tauri-apps/api/mocks";
import { beforeEach, describe, expect, it } from "vitest";

import { ThemeProvider } from "../../design";
import { useHomeLocationStore } from "../network/store/homeLocationStore";
import { HomeLocationSection } from "./HomeLocationSection";

function renderSection() {
  return render(
    <ThemeProvider>
      <HomeLocationSection />
    </ThemeProvider>,
  );
}

function enter(lat: string, lon: string) {
  fireEvent.change(screen.getByLabelText("Latitude"), { target: { value: lat } });
  fireEvent.change(screen.getByLabelText("Longitude"), { target: { value: lon } });
  fireEvent.click(screen.getByRole("button", { name: "Set location" }));
}

beforeEach(() => {
  useHomeLocationStore.setState({ homeLocation: null, bannerIgnored: false });
  window.localStorage.clear();
});

describe("HomeLocationSection", () => {
  it("sets the home location from the native command", async () => {
    mockIPC((cmd) =>
      cmd === "current_location" ? { lat: 1.5, lon: 2.5, accuracyM: null } : undefined,
    );
    renderSection();
    fireEvent.click(screen.getByRole("button", { name: "Use current location" }));
    await waitFor(() =>
      expect(useHomeLocationStore.getState().homeLocation).toEqual({ lat: 1.5, lon: 2.5 }),
    );
    expect(screen.getByText("1.500, 2.500")).toBeInTheDocument();
  });

  it("shows the typed error text when the OS denies access", async () => {
    mockIPC((cmd) =>
      cmd === "current_location"
        ? Promise.reject({ kind: "permissionDenied", platform: "windows" })
        : undefined,
    );
    renderSection();
    fireEvent.click(screen.getByRole("button", { name: "Use current location" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      /Let desktop apps access your location/,
    );
    expect(useHomeLocationStore.getState().homeLocation).toBeNull();
  });

  it("sets a valid manual entry", () => {
    renderSection();
    enter("48.8566", "2.3522");
    expect(useHomeLocationStore.getState().homeLocation).toEqual({ lat: 48.8566, lon: 2.3522 });
  });

  it("stores a DMS entry as the converted decimal and shows it back", () => {
    renderSection();
    enter(`47°36'22.3"N`, `122°19'55.6"W`);
    const stored = useHomeLocationStore.getState().homeLocation;
    expect(stored?.lat).toBeCloseTo(47.6062, 3);
    expect(stored?.lon).toBeCloseTo(-122.3321, 3);
    expect(screen.getByLabelText("Latitude")).toHaveValue(stored?.lat.toFixed(6));
    expect(screen.getByLabelText("Longitude")).toHaveValue(stored?.lon.toFixed(6));
  });

  it("splits a full pair pasted into the latitude field and fills the longitude", () => {
    renderSection();
    enter("47.6062, -122.3321", "");
    expect(useHomeLocationStore.getState().homeLocation).toEqual({ lat: 47.6062, lon: -122.3321 });
  });

  it("refuses out-of-range manual entry and says why", () => {
    renderSection();
    enter("95", "-200");
    expect(screen.getByText("Latitude must be between -90 and 90.")).toBeInTheDocument();
    expect(screen.getByText("Longitude must be between -180 and 180.")).toBeInTheDocument();
    expect(screen.getByLabelText("Latitude")).toHaveAttribute("aria-invalid", "true");
    expect(useHomeLocationStore.getState().homeLocation).toBeNull();
  });

  it("keeps the privacy copy accurate", () => {
    renderSection();
    expect(
      screen.getByText(/this app itself sends no data to any external service/),
    ).toBeInTheDocument();
  });
});
