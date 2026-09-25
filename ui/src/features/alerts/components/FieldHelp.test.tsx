import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { FieldHelp } from "./FieldHelp";

describe("FieldHelp", () => {
  it("carries its own accessible name, independent of the tooltip description", () => {
    render(<FieldHelp label="Cooldown (seconds)" description="Minimum time between re-fires." />);

    const button = screen.getByRole("button", { name: "Cooldown (seconds) help" });
    expect(button).toBeInTheDocument();
    // Not shown until hovered/focused - a tooltip is a description, never a name.
    expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();
  });

  it("makes the description reachable via aria-describedby once focused, and hides it on blur", () => {
    render(<FieldHelp label="Hysteresis" description="Stops fire/resolve flapping." />);
    const button = screen.getByRole("button", { name: "Hysteresis help" });

    fireEvent.focus(button);
    const tooltip = screen.getByRole("tooltip");
    expect(tooltip).toHaveTextContent("Stops fire/resolve flapping.");
    expect(button).toHaveAttribute("aria-describedby", tooltip.id);

    fireEvent.blur(button);
    expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();
  });

  it("is keyboard-dismissible via Escape, not only hover-only", () => {
    render(<FieldHelp label="Severity" description="Carried through to the alert record." />);
    const button = screen.getByRole("button", { name: "Severity help" });

    fireEvent.focus(button);
    expect(screen.getByRole("tooltip")).toBeInTheDocument();

    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();
  });
});
