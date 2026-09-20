import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { Tooltip } from "./Tooltip";

function renderTooltip() {
  return render(
    <Tooltip label="Overview">
      <button type="button" aria-label="Overview">
        ◈
      </button>
    </Tooltip>,
  );
}

describe("Tooltip", () => {
  it("is not in the document until hover or focus", () => {
    renderTooltip();
    expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();
  });

  it("shows a role=tooltip element on focus whose id matches the trigger's aria-describedby", () => {
    renderTooltip();
    const trigger = screen.getByRole("button", { name: "Overview" });

    fireEvent.focus(trigger);

    const bubble = screen.getByRole("tooltip");
    expect(bubble).toHaveTextContent("Overview");
    expect(trigger.getAttribute("aria-describedby")).toBe(bubble.id);
  });

  it("shows on hover too", () => {
    renderTooltip();
    const trigger = screen.getByRole("button", { name: "Overview" });

    fireEvent.mouseEnter(trigger);

    expect(screen.getByRole("tooltip")).toHaveTextContent("Overview");
  });

  it("hides on Escape", () => {
    renderTooltip();
    const trigger = screen.getByRole("button", { name: "Overview" });

    fireEvent.focus(trigger);
    expect(screen.getByRole("tooltip")).toBeInTheDocument();

    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();
  });

  it("hides on blur", () => {
    renderTooltip();
    const trigger = screen.getByRole("button", { name: "Overview" });

    fireEvent.focus(trigger);
    expect(screen.getByRole("tooltip")).toBeInTheDocument();

    fireEvent.blur(trigger);
    expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();
  });

  it("hides on mouse leave", () => {
    renderTooltip();
    const trigger = screen.getByRole("button", { name: "Overview" });

    fireEvent.mouseEnter(trigger);
    expect(screen.getByRole("tooltip")).toBeInTheDocument();

    fireEvent.mouseLeave(trigger);
    expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();
  });
});
