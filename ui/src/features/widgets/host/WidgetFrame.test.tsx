import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { WidgetFrame } from "./WidgetFrame";
import "../widgets.css";

/**
 * Item 8-4: the frame used to render an always-on title row (`.au-widget-frame__handle`) that ate
 * most of a small widget's height. It's now an absolutely-positioned, hidden-by-default overlay
 * so tiles get almost the entire window - see `widgets.css`.
 */
describe("WidgetFrame", () => {
  it("has no always-on title row - the title/close overlay sits outside layout flow, hidden by default", () => {
    const { container } = render(<WidgetFrame title="Full Strip">content</WidgetFrame>);

    expect(container.querySelector(".au-widget-frame__handle")).toBeNull();

    const overlay = container.querySelector(".au-widget-frame__overlay");
    expect(overlay).not.toBeNull();
    const style = getComputedStyle(overlay as Element);
    expect(style.position).toBe("absolute");
    expect(style.opacity).toBe("0");
  });

  it("keeps the close button reachable without a mouse even though it's hover/focus-only", () => {
    render(<WidgetFrame title="Full Strip">content</WidgetFrame>);

    const close = screen.getByRole("button", { name: "Close widget" });
    // Present in the tab order (no `display: none`/`hidden`) and independently
    // clickable even while its transparent overlay parent ignores pointer events.
    expect(getComputedStyle(close).pointerEvents).toBe("auto");
    close.focus();
    expect(close).toHaveFocus();
  });
});
