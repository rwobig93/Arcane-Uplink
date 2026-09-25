import { render, screen } from "@testing-library/react";
import { axe } from "vitest-axe";
import { describe, expect, it, vi } from "vitest";

import { Spinner } from "./Spinner";

const mockUsePrefersReducedMotion = vi.fn(() => false);
vi.mock("../../hooks/usePrefersReducedMotion", () => ({
  usePrefersReducedMotion: () => mockUsePrefersReducedMotion(),
}));

describe("Spinner", () => {
  it("renders a status role with a decorative, aria-hidden ring", () => {
    render(<Spinner />);
    const status = screen.getByRole("status");
    const ring = status.querySelector(".au-spinner__ring");
    expect(ring).not.toBeNull();
    expect(ring).toHaveAttribute("aria-hidden", "true");
  });

  it("applies the requested size class, defaulting to md", () => {
    const { rerender } = render(<Spinner />);
    expect(screen.getByRole("status")).toHaveClass("au-spinner--md");

    rerender(<Spinner size="lg" />);
    expect(screen.getByRole("status")).toHaveClass("au-spinner--lg");
  });

  it("gives assistive tech a single 'Loading' announcement via a visually-hidden node", () => {
    render(<Spinner />);
    expect(screen.getByRole("status").querySelector(".au-spinner__sr-only")).toHaveTextContent(
      "Loading",
    );
  });

  it("accepts a custom label", () => {
    render(<Spinner label="Connecting" />);
    expect(screen.getByRole("status")).toHaveTextContent("Connecting");
  });

  it("applies the rotation class when motion is not reduced", () => {
    mockUsePrefersReducedMotion.mockReturnValue(false);
    render(<Spinner />);
    expect(screen.getByRole("status").querySelector(".au-spinner__ring--spin")).not.toBeNull();
  });

  it("drops the rotation class and shows a static ring under prefers-reduced-motion", () => {
    mockUsePrefersReducedMotion.mockReturnValue(true);
    render(<Spinner />);
    const status = screen.getByRole("status");
    expect(status.querySelector(".au-spinner__ring--spin")).toBeNull();
    expect(status.querySelector(".au-spinner__ring")).not.toBeNull();
  });

  it("has zero axe violations", async () => {
    mockUsePrefersReducedMotion.mockReturnValue(false);
    const { container } = render(<Spinner />);
    const results = await axe(container);
    expect(results.violations).toEqual([]);
  });
});
