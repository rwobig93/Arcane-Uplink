import { act, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { LastUpdated } from "./LastUpdated";
import { formatRelativeAge, isStale } from "./relativeAge";

describe("formatRelativeAge", () => {
  const now = 1_700_000_100_000;

  it("formats a few fixed offsets", () => {
    expect(formatRelativeAge(now, now)).toBe("just now");
    expect(formatRelativeAge(now - 500, now)).toBe("just now");
    expect(formatRelativeAge(now - 12_000, now)).toBe("12s ago");
    expect(formatRelativeAge(now - 59_000, now)).toBe("59s ago");
    expect(formatRelativeAge(now - 90_000, now)).toBe("1m ago");
    expect(formatRelativeAge(now - 3_600_000, now)).toBe("1h ago");
    expect(formatRelativeAge(now - 90_000_000, now)).toBe("1d ago");
  });

  it("clamps clock skew (receivedAtMs after now) to zero instead of a negative age", () => {
    expect(formatRelativeAge(now + 5_000, now)).toBe("just now");
  });
});

describe("isStale", () => {
  it("is never stale while unknown (null)", () => {
    expect(isStale(null, 1_000_000, 30_000)).toBe(false);
  });

  it("crosses at the threshold", () => {
    expect(isStale(0, 30_000, 30_000)).toBe(false);
    expect(isStale(0, 30_001, 30_000)).toBe(true);
  });
});

describe("LastUpdated", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(1_700_000_000_000);
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("shows the unknown label when receivedAtMs is null", () => {
    render(<LastUpdated receivedAtMs={null} />);
    expect(screen.getByText("Updated Unknown")).toBeInTheDocument();
  });

  it("renders fresh data without the stale class", () => {
    const now = Date.now();
    render(<LastUpdated receivedAtMs={now - 5_000} staleAfterMs={30_000} />);
    expect(screen.getByText("Updated 5s ago")).not.toHaveClass("au-last-updated--stale");
  });

  it("switches to the stale style once past staleAfterMs, ticking live off the shared clock", () => {
    const now = Date.now();
    render(<LastUpdated receivedAtMs={now - 25_000} staleAfterMs={30_000} />);
    expect(screen.getByText("Updated 25s ago")).not.toHaveClass("au-last-updated--stale");

    act(() => vi.advanceTimersByTime(10_000));
    expect(screen.getByText("Updated 35s ago")).toHaveClass("au-last-updated--stale");
  });

  it("includes both receive and sample time in the tooltip title", () => {
    const now = Date.now();
    render(<LastUpdated receivedAtMs={now} serverTimestampMs={now - 1_000} />);
    const title = screen.getByText("Updated just now").getAttribute("title") ?? "";
    expect(title).toContain("Received at");
    expect(title).toContain("Sampled at");
  });

  it("defaults to an 'Updated' prefix so the readout states a subject", () => {
    const now = Date.now();
    render(<LastUpdated receivedAtMs={now} />);
    expect(screen.getByText("Updated just now")).toBeInTheDocument();
  });

  it("lets a caller override the prefix", () => {
    const now = Date.now();
    render(<LastUpdated receivedAtMs={now} prefix="Sampled" />);
    expect(screen.getByText("Sampled just now")).toBeInTheDocument();
  });

  it("omits the prefix entirely when passed an empty string", () => {
    const now = Date.now();
    render(<LastUpdated receivedAtMs={now} prefix="" />);
    expect(screen.getByText("just now")).toBeInTheDocument();
  });

  it("shares a single interval across multiple mounted instances", () => {
    const spy = vi.spyOn(global, "setInterval");
    const now = Date.now();
    render(
      <>
        <LastUpdated receivedAtMs={now} />
        <LastUpdated receivedAtMs={now - 1_000} />
      </>,
    );
    expect(spy).toHaveBeenCalledTimes(1);
  });

  it("tears the shared interval down once every instance unmounts", () => {
    const clearSpy = vi.spyOn(global, "clearInterval");
    const now = Date.now();
    const { unmount } = render(<LastUpdated receivedAtMs={now} />);
    unmount();
    expect(clearSpy).toHaveBeenCalledTimes(1);
  });
});
