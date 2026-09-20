import { render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import type { ModeInfo, WidgetMode } from "../lib/types";
import { ModeSelect } from "./ModeSelect";

const baseModes: ModeInfo[] = [
  { mode: "window", available: true, reason: null, note: null },
  { mode: "alwaysOnTop", available: true, reason: null, note: null },
  { mode: "onDesktop", available: true, reason: null, note: null },
];

function renderSelect(modes: ModeInfo[], value: WidgetMode = "onDesktop") {
  render(<ModeSelect id="mode" value={value} modes={modes} onChange={vi.fn()} />);
}

describe("ModeSelect", () => {
  it("disables an unavailable mode and shows its reason", () => {
    const modes = baseModes.map((m) =>
      m.mode === "onDesktop" ? { ...m, available: false, reason: "not supported here" } : m,
    );
    renderSelect(modes);

    expect(screen.getByRole("option", { name: /On desktop \(unavailable\)/ })).toBeDisabled();
    expect(screen.getByText(/On desktop: not supported here/)).toBeInTheDocument();
  });

  it("keeps a mode with a note enabled and shows the note, not as an error (Wayland-style availability)", () => {
    const modes: ModeInfo[] = baseModes.map((m) =>
      m.mode === "onDesktop"
        ? { ...m, available: true, reason: null, note: "behaves like a normal window here" }
        : m,
    );
    renderSelect(modes);

    const option = screen.getByRole("option", { name: "On desktop" });
    expect(option).not.toBeDisabled();
    expect(screen.queryByText(/unavailable/)).not.toBeInTheDocument();

    const note = screen.getByText(/On desktop: behaves like a normal window here/);
    expect(note).toBeInTheDocument();
    expect(note).toHaveClass("au-widgets__hint");
    expect(note).not.toHaveClass("au-widgets__error");
  });

  it("shows nothing extra for a plain available mode with no note", () => {
    renderSelect(baseModes);

    expect(screen.queryByText(/unavailable/)).not.toBeInTheDocument();
    expect(document.querySelectorAll(".au-widgets__hint")).toHaveLength(0);
  });
});
