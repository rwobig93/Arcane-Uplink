import { render } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { Icon, type IconName } from "./Icon";

const ALL_NAMES: IconName[] = [
  "overview",
  "resources",
  "installs",
  "network",
  "reachability",
  "alerts",
  "widgets",
  "settings",
  "about",
];

describe("Icon", () => {
  it("renders at the requested size", () => {
    const { container } = render(<Icon name="overview" size={32} />);
    const svg = container.querySelector("svg");
    expect(svg).toHaveAttribute("width", "32");
    expect(svg).toHaveAttribute("height", "32");
  });

  it("defaults to size 20 when no size is given", () => {
    const { container } = render(<Icon name="overview" />);
    const svg = container.querySelector("svg");
    expect(svg).toHaveAttribute("width", "20");
    expect(svg).toHaveAttribute("height", "20");
  });

  it("draws with currentColor so theming controls it", () => {
    const { container } = render(<Icon name="resources" />);
    expect(container.querySelector("svg")).toHaveAttribute("stroke", "currentColor");
  });

  it("is purely decorative and never exposes a competing accessible name", () => {
    const { container } = render(<Icon name="network" />);
    const svg = container.querySelector("svg");
    expect(svg).toHaveAttribute("aria-hidden", "true");
    expect(svg).toHaveAttribute("focusable", "false");
    expect(svg).not.toHaveAttribute("aria-label");
    expect(svg).not.toHaveAttribute("role");
  });

  it("merges a caller className onto the svg alongside the base class", () => {
    const { container } = render(<Icon name="settings" className="au-sidebar__glyph" />);
    const svg = container.querySelector("svg");
    expect(svg).toHaveClass("au-icon");
    expect(svg).toHaveClass("au-sidebar__glyph");
  });

  it("renders every icon in the set with at least one shape on the shared grid", () => {
    for (const name of ALL_NAMES) {
      const { container } = render(<Icon name={name} />);
      const svg = container.querySelector("svg");
      expect(svg).toHaveAttribute("viewBox", "0 0 24 24");
      expect(svg?.children.length).toBeGreaterThan(0);
    }
  });
});
