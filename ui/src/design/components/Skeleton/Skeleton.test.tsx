import { render, screen } from "@testing-library/react";
import { axe } from "vitest-axe";
import { describe, expect, it, vi } from "vitest";

import { Skeleton } from "./Skeleton";

const mockUsePrefersReducedMotion = vi.fn(() => false);
vi.mock("../../hooks/usePrefersReducedMotion", () => ({
  usePrefersReducedMotion: () => mockUsePrefersReducedMotion(),
}));

describe("Skeleton", () => {
  it("renders the block variant with a single shimmering shape", () => {
    render(<Skeleton variant="block" width={200} height={20} />);
    const status = screen.getByRole("status");
    expect(status.querySelectorAll(".au-skeleton__shape")).toHaveLength(1);
  });

  it("renders the text variant with the requested line count, shortening the last line", () => {
    render(<Skeleton variant="text" lines={4} />);
    const lines = screen.getByRole("status").querySelectorAll(".au-skeleton__line");
    expect(lines).toHaveLength(4);
    expect(lines[3]).toHaveStyle({ width: "60%" });
  });

  it("defaults to at least one line even if lines is 0", () => {
    render(<Skeleton variant="text" lines={0} />);
    expect(screen.getByRole("status").querySelectorAll(".au-skeleton__line")).toHaveLength(1);
  });

  it("renders the chart variant", () => {
    render(<Skeleton variant="chart" />);
    expect(screen.getByRole("status")).toHaveClass("au-skeleton--chart");
  });

  it("gives assistive tech a single 'Loading' announcement via a visually-hidden node", () => {
    render(<Skeleton variant="block" />);
    const status = screen.getByRole("status");
    expect(status.querySelector(".au-skeleton__sr-only")).toHaveTextContent("Loading");
    expect(status.querySelector(".au-skeleton__shape")).toHaveAttribute("aria-hidden", "true");
  });

  it("accepts a custom label", () => {
    render(<Skeleton variant="block" label="Fetching hosts" />);
    expect(screen.getByRole("status")).toHaveTextContent("Fetching hosts");
  });

  it("applies the shimmer animation class when motion is not reduced", () => {
    mockUsePrefersReducedMotion.mockReturnValue(false);
    render(<Skeleton variant="block" />);
    expect(screen.getByRole("status").querySelector(".au-skeleton__pulse")).not.toBeNull();
  });

  it("drops the shimmer animation class and falls back to a static fill under prefers-reduced-motion", () => {
    mockUsePrefersReducedMotion.mockReturnValue(true);
    render(<Skeleton variant="block" />);
    expect(screen.getByRole("status").querySelector(".au-skeleton__pulse")).toBeNull();
    expect(screen.getByRole("status").querySelector(".au-skeleton__shape")).not.toBeNull();
  });

  it("drops the shimmer animation class for the text variant too under prefers-reduced-motion", () => {
    mockUsePrefersReducedMotion.mockReturnValue(true);
    render(<Skeleton variant="text" lines={2} />);
    expect(screen.getByRole("status").querySelectorAll(".au-skeleton__pulse")).toHaveLength(0);
  });

  it("has zero axe violations", async () => {
    mockUsePrefersReducedMotion.mockReturnValue(false);
    const { container } = render(<Skeleton variant="block" />);
    const results = await axe(container);
    expect(results.violations).toEqual([]);
  });
});
