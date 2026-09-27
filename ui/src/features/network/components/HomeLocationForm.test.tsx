import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { HomeLocationForm } from "./HomeLocationForm";

function enter(lat: string, lon: string) {
  fireEvent.change(screen.getByLabelText("Latitude"), { target: { value: lat } });
  fireEvent.change(screen.getByLabelText("Longitude"), { target: { value: lon } });
  fireEvent.click(screen.getByRole("button", { name: "Set location" }));
}

describe("HomeLocationForm", () => {
  it("renders labelled latitude and longitude inputs", () => {
    render(<HomeLocationForm setManualLocation={vi.fn()} />);
    expect(screen.getByLabelText("Latitude")).toBeInTheDocument();
    expect(screen.getByLabelText("Longitude")).toBeInTheDocument();
  });

  it("sets a valid manual entry", () => {
    const setManualLocation = vi.fn();
    render(<HomeLocationForm setManualLocation={setManualLocation} />);
    enter("48.8566", "2.3522");
    expect(setManualLocation).toHaveBeenCalledWith({ lat: 48.8566, lon: 2.3522 });
  });

  it("stores a DMS entry as the converted decimal and shows it back", () => {
    const setManualLocation = vi.fn();
    render(<HomeLocationForm setManualLocation={setManualLocation} />);
    enter(`47°36'22.3"N`, `122°19'55.6"W`);
    const [location] = setManualLocation.mock.calls[0] as [{ lat: number; lon: number }];
    expect(location.lat).toBeCloseTo(47.6062, 3);
    expect(location.lon).toBeCloseTo(-122.3321, 3);
    expect(screen.getByLabelText("Latitude")).toHaveValue(location.lat.toFixed(6));
    expect(screen.getByLabelText("Longitude")).toHaveValue(location.lon.toFixed(6));
  });

  it("splits a full pair pasted into the latitude field and fills the longitude", () => {
    const setManualLocation = vi.fn();
    render(<HomeLocationForm setManualLocation={setManualLocation} />);
    enter("47.6062, -122.3321", "");
    expect(setManualLocation).toHaveBeenCalledWith({ lat: 47.6062, lon: -122.3321 });
  });

  it("refuses out-of-range manual entry, surfaces an error and does not set a location", () => {
    const setManualLocation = vi.fn();
    render(<HomeLocationForm setManualLocation={setManualLocation} />);
    enter("95", "-200");
    expect(screen.getByText("Latitude must be between -90 and 90.")).toBeInTheDocument();
    expect(screen.getByText("Longitude must be between -180 and 180.")).toBeInTheDocument();
    expect(screen.getByLabelText("Latitude")).toHaveAttribute("aria-invalid", "true");
    expect(setManualLocation).not.toHaveBeenCalled();
  });
});
