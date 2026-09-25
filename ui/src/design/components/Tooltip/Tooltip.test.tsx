import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { ThemeProvider } from "../../theme/ThemeProvider";
import { themes } from "../../tokens/themes";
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

  // Regression test for plan item 14-1: Tooltip is `createPortal(...,
  // document.body)`, a sibling of ThemeProvider's `.au-theme-root` wrapper,
  // not a descendant, so tooltip.css's `var(--au-color-*)` rules (the
  // background/color/border on `.au-tooltip`) used to resolve to nothing -
  // the tooltip rendered fully invisible, not just wrong-coloured. jsdom
  // does not resolve `var()` in `getComputedStyle` at all (see the
  // `theme-contrast.test.tsx` note on unreliable computed-style CSS
  // support), so this asserts on the same lower-level, still-real signal as
  // the Modal test: `document.documentElement.style` (what `ThemeProvider`
  // now writes to for every portal in the document) actually carries the
  // active theme's resolved value while the tooltip is shown.
  it("makes the active theme's colours resolvable at document.documentElement while the portalled tooltip is visible", () => {
    render(
      <ThemeProvider defaultThemeId="arcane">
        <Tooltip label="Overview">
          <button type="button" aria-label="Overview">
            ◈
          </button>
        </Tooltip>
      </ThemeProvider>,
    );
    const trigger = screen.getByRole("button", { name: "Overview" });

    fireEvent.focus(trigger);

    expect(screen.getByRole("tooltip")).toBeInTheDocument();
    expect(document.documentElement.style.getPropertyValue("--au-color-background-raised")).toBe(
      themes.arcane.colors.background.raised,
    );
    expect(document.documentElement.style.getPropertyValue("--au-color-text-primary")).toBe(
      themes.arcane.colors.text.primary,
    );
  });
});
