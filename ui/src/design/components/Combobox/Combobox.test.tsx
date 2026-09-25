import { fireEvent, render, screen } from "@testing-library/react";
import type { ComponentProps } from "react";
import { describe, expect, it, vi } from "vitest";

import { Combobox, type ComboboxOption } from "./Combobox";

const OPTIONS: ComboboxOption[] = [
  { value: "resources.cpu.total_pct", label: "CPU total %" },
  { value: "resources.disk.read_bps[sda]", label: "Disk read (sda)" },
  { value: "resources.mem.used_pct", label: "Memory used %" },
];

function renderCombobox(overrides: Partial<ComponentProps<typeof Combobox>> = {}) {
  const onChange = overrides.onChange ?? vi.fn();
  const utils = render(
    <Combobox
      id="series"
      options={OPTIONS}
      value=""
      onChange={onChange}
      ariaLabel="Metric series"
      {...overrides}
    />,
  );
  return { ...utils, onChange, input: screen.getByRole("combobox", { name: "Metric series" }) };
}

describe("Combobox", () => {
  it("carries an accessible name on the input", () => {
    renderCombobox();
    expect(screen.getByRole("combobox", { name: "Metric series" })).toBeInTheDocument();
  });

  it("filters options by a case-insensitive substring as the user types", () => {
    const { input } = renderCombobox();
    fireEvent.change(input, { target: { value: "disk" } });

    const options = screen.getAllByRole("option");
    expect(options).toHaveLength(1);
    expect(options[0]).toHaveTextContent("Disk read (sda)");
  });

  it("renders the empty state with emptyMessage when nothing matches", () => {
    const { input } = renderCombobox({ emptyMessage: "No series found" });
    fireEvent.change(input, { target: { value: "nonexistent-series" } });

    expect(screen.getByText("No series found")).toBeInTheDocument();
    expect(screen.queryAllByRole("option")).toHaveLength(0);
  });

  it("tracks the active option via aria-activedescendant while navigating with the keyboard", () => {
    const { input } = renderCombobox();
    fireEvent.keyDown(input, { key: "ArrowDown" }); // opens, activates the first option
    fireEvent.keyDown(input, { key: "ArrowDown" }); // moves to the second option

    const activeId = input.getAttribute("aria-activedescendant");
    expect(activeId).toBeTruthy();
    const options = screen.getAllByRole("option");
    expect(options[1].id).toBe(activeId);
    expect(options[1]).toHaveAttribute("aria-selected", "true");
    expect(options[0]).toHaveAttribute("aria-selected", "false");
  });

  it("selects an option end to end with no mouse: type to filter, arrow to the match, Enter to commit", () => {
    const { input, onChange } = renderCombobox();
    fireEvent.change(input, { target: { value: "mem" } });
    fireEvent.keyDown(input, { key: "ArrowDown" }); // activates the sole filtered match
    fireEvent.keyDown(input, { key: "Enter" });

    expect(onChange).toHaveBeenCalledWith("resources.mem.used_pct");
    expect(input).toHaveValue("Memory used %");
    expect(input).toHaveAttribute("aria-expanded", "false");
  });

  it("restores the prior value and discards the in-progress edit on Escape", () => {
    const { input, onChange } = renderCombobox({ value: "resources.cpu.total_pct" });
    expect(input).toHaveValue("CPU total %");

    fireEvent.change(input, { target: { value: "something else entirely" } });
    fireEvent.keyDown(input, { key: "Escape" });

    expect(input).toHaveValue("CPU total %");
    expect(input).toHaveAttribute("aria-expanded", "false");
    expect(onChange).not.toHaveBeenCalled();
  });

  it("rejects a typed value with no match when allowCustomValue is false", () => {
    const { input, onChange } = renderCombobox({ allowCustomValue: false, value: "" });
    fireEvent.change(input, { target: { value: "resources.gpu.not_sampled_yet" } });
    fireEvent.keyDown(input, { key: "Enter" });

    expect(onChange).not.toHaveBeenCalled();
    expect(input).toHaveValue("");
  });

  it("accepts a typed value with no match when allowCustomValue is true", () => {
    const { input, onChange } = renderCombobox({ allowCustomValue: true, value: "" });
    fireEvent.change(input, { target: { value: "resources.gpu.not_sampled_yet" } });
    fireEvent.keyDown(input, { key: "Enter" });

    expect(onChange).toHaveBeenCalledWith("resources.gpu.not_sampled_yet");
    expect(input).toHaveValue("resources.gpu.not_sampled_yet");
  });

  it("also rejects an unresolved value on blur (e.g. tabbing away), not only on Enter", () => {
    const { input, onChange } = renderCombobox({ allowCustomValue: false, value: "" });
    fireEvent.change(input, { target: { value: "typo'd series" } });
    fireEvent.blur(input);

    expect(onChange).not.toHaveBeenCalled();
    expect(input).toHaveValue("");
  });
});
