import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { ThemeProvider, themes } from "../../../design";
import { heatmapColor, heatmapTextColor } from "../lib/heatmapColor";
import { CpuHeatmap } from "./CpuHeatmap";

const stops = {
  success: themes.arcane.colors.status.success,
  warning: themes.arcane.colors.status.warning,
  danger: themes.arcane.colors.status.danger,
};

function renderHeatmap(perCorePct: number[] | null) {
  return render(
    <ThemeProvider>
      <CpuHeatmap perCorePct={perCorePct} />
    </ThemeProvider>,
  );
}

describe("CpuHeatmap", () => {
  it("shows every core's number and percentage", () => {
    renderHeatmap([12, 87]);
    expect(screen.getByText("C0")).toBeInTheDocument();
    expect(screen.getByText("12%")).toBeInTheDocument();
    expect(screen.getByText("C1")).toBeInTheDocument();
    expect(screen.getByText("87%")).toBeInTheDocument();
  });

  it("shows a dash, not 0, for an unknown core value", () => {
    renderHeatmap([50, Number.NaN]);
    const cells = screen.getAllByRole("listitem");
    expect(cells[1]).toHaveTextContent("—");
    expect(cells[1]).not.toHaveTextContent("0%");
    expect(screen.queryByText("0%")).not.toBeInTheDocument();
  });

  it("picks a text colour that contrasts with the cell's fill", () => {
    renderHeatmap([0, 100]);
    const cells = screen.getAllByRole("listitem");

    const lowBackground = heatmapColor(0, stops);
    const highBackground = heatmapColor(100, stops);
    expect(cells[0]).toHaveStyle({ color: heatmapTextColor(lowBackground) });
    expect(cells[1]).toHaveStyle({ color: heatmapTextColor(highBackground) });
    // The two fills are different enough that they resolve to different
    // (contrasting) text colours - not the same colour for every cell.
    expect(heatmapTextColor(lowBackground)).not.toBe(heatmapTextColor(highBackground));
  });
});
