import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { ExportButtons } from "./ExportButtons";

describe("ExportButtons", () => {
  it("calls onExportCsv/onExportJson from their respective buttons", () => {
    const onExportCsv = vi.fn();
    const onExportJson = vi.fn();
    render(
      <ExportButtons label="inventory" onExportCsv={onExportCsv} onExportJson={onExportJson} />,
    );

    fireEvent.click(screen.getByRole("button", { name: "Export inventory CSV" }));
    fireEvent.click(screen.getByRole("button", { name: "Export inventory JSON" }));

    expect(onExportCsv).toHaveBeenCalledTimes(1);
    expect(onExportJson).toHaveBeenCalledTimes(1);
  });

  it("disables both buttons when disabled", () => {
    render(
      <ExportButtons label="timeline" onExportCsv={() => {}} onExportJson={() => {}} disabled />,
    );

    expect(screen.getByRole("button", { name: "Export timeline CSV" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Export timeline JSON" })).toBeDisabled();
  });

  it("exposes an accessible group labelled with the given label", () => {
    render(<ExportButtons label="inventory" onExportCsv={() => {}} onExportJson={() => {}} />);
    expect(screen.getByRole("group", { name: "Export inventory" })).toBeInTheDocument();
  });
});
