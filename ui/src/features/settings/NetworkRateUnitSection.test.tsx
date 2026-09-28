import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { ThemeProvider } from "../../design";
import { useUiStore } from "../../app/store/uiStore";
import { NetworkRateUnitSection } from "./NetworkRateUnitSection";

function renderSection() {
  return render(
    <ThemeProvider>
      <NetworkRateUnitSection />
    </ThemeProvider>,
  );
}

afterEach(() => {
  useUiStore.setState({ networkRateUnit: "bits" });
});

describe("NetworkRateUnitSection", () => {
  it("defaults to bits, matching the store's default", () => {
    renderSection();
    expect(screen.getByLabelText("Throughput display")).toHaveValue("bits");
  });

  it("is a UI-only preference - no agent round-trip, changing it updates the store directly", () => {
    renderSection();
    fireEvent.change(screen.getByLabelText("Throughput display"), { target: { value: "bytes" } });

    expect(useUiStore.getState().networkRateUnit).toBe("bytes");
    expect(screen.getByLabelText("Throughput display")).toHaveValue("bytes");
  });

  it("reflects the store's current value even when changed elsewhere", () => {
    renderSection();
    act(() => useUiStore.setState({ networkRateUnit: "bytes" }));
    expect(screen.getByLabelText("Throughput display")).toHaveValue("bytes");
  });
});
