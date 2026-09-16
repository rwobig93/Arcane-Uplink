import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import type { generated } from "../../../app/ipc/pillars";
import { ThemeProvider } from "../../../design";
import { TemperaturesPanel } from "./TemperaturesPanel";

type ResourceCapabilities = generated.resources.ResourceCapabilities;

function capabilities(overrides: Partial<ResourceCapabilities> = {}): ResourceCapabilities {
  return {
    cpu_frequency_available: true,
    disk_io_available: true,
    gpu_available: false,
    per_process_gpu_available: false,
    pressure_available: false,
    load_average_available: true,
    temperatures_available: false,
    smart_available: false,
    cpu_temps_requires: null,
    cpu_temps_action_url: null,
    ...overrides,
  };
}

function renderPanel(props: Parameters<typeof TemperaturesPanel>[0]) {
  return render(
    <ThemeProvider>
      <TemperaturesPanel {...props} />
    </ThemeProvider>,
  );
}

describe("TemperaturesPanel", () => {
  it("renders the PawnIO CTA with a link to the action URL when cpu_temps_requires is set", () => {
    renderPanel({
      temperatures: [],
      gpus: [],
      capabilities: capabilities({
        cpu_temps_requires: "PawnIO is not installed",
        cpu_temps_action_url: "https://pawnio.eu/",
      }),
    });
    expect(screen.getByText("PawnIO is not installed")).toBeInTheDocument();
    const link = screen.getByRole("link", { name: "Get PawnIO" });
    expect(link).toHaveAttribute("href", "https://pawnio.eu/");
  });

  it("does not render the CTA once temperatures are available", () => {
    renderPanel({
      temperatures: [{ label: "Package", celsius: 55 }],
      gpus: [],
      capabilities: capabilities({ temperatures_available: true }),
    });
    expect(screen.queryByRole("link", { name: "Get PawnIO" })).not.toBeInTheDocument();
    expect(screen.getByText("Package")).toBeInTheDocument();
    expect(screen.getByText("55°C")).toBeInTheDocument();
  });

  it("shows a plain 'not available' message when there is no CTA to offer (e.g. Linux, unsupported CPU)", () => {
    renderPanel({ temperatures: [], gpus: [], capabilities: capabilities() });
    expect(screen.queryByRole("link", { name: "Get PawnIO" })).not.toBeInTheDocument();
    expect(
      screen.getByText("CPU temperatures are not available on this system"),
    ).toBeInTheDocument();
  });

  it("renders GPU temperatures independently of the CPU CTA", () => {
    renderPanel({
      temperatures: [],
      gpus: [
        {
          index: 0,
          name: "RTX 4090",
          util_pct: 10,
          memory_used_bytes: null,
          memory_total_bytes: null,
          temperature_c: 62,
        },
      ],
      capabilities: capabilities({
        cpu_temps_requires: "PawnIO is not installed",
        cpu_temps_action_url: "https://pawnio.eu/",
      }),
    });
    expect(screen.getByRole("link", { name: "Get PawnIO" })).toBeInTheDocument();
    expect(screen.getByText("RTX 4090")).toBeInTheDocument();
    expect(screen.getByText("62°C")).toBeInTheDocument();
  });
});
