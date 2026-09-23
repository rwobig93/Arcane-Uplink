import { describe, expect, it } from "vitest";

import { isQuietHoursActive, minutesToTimeInput, timeInputToMinutes } from "./quietHours";

describe("minutesToTimeInput / timeInputToMinutes", () => {
  it("round-trips a minute-of-day value through an HH:MM string", () => {
    expect(minutesToTimeInput(0)).toBe("00:00");
    expect(minutesToTimeInput(90)).toBe("01:30");
    expect(minutesToTimeInput(23 * 60 + 59)).toBe("23:59");
    expect(timeInputToMinutes("01:30")).toBe(90);
    expect(timeInputToMinutes("23:59")).toBe(23 * 60 + 59);
  });
});

describe("isQuietHoursActive", () => {
  it("is never active when disabled, even inside the configured window", () => {
    const quietHours = { enabled: false, start_minute_of_day: 60, end_minute_of_day: 120 };
    expect(isQuietHoursActive(quietHours, 90)).toBe(false);
  });

  it("is never active when start === end (window disabled per the generated type's doc comment)", () => {
    const quietHours = { enabled: true, start_minute_of_day: 60, end_minute_of_day: 60 };
    expect(isQuietHoursActive(quietHours, 60)).toBe(false);
  });

  it("handles a same-day window (start < end)", () => {
    const quietHours = { enabled: true, start_minute_of_day: 60, end_minute_of_day: 120 };
    expect(isQuietHoursActive(quietHours, 59)).toBe(false);
    expect(isQuietHoursActive(quietHours, 60)).toBe(true);
    expect(isQuietHoursActive(quietHours, 90)).toBe(true);
    expect(isQuietHoursActive(quietHours, 120)).toBe(false);
  });

  it("handles an overnight-spanning window (start > end, wraps past midnight)", () => {
    // 22:00 -> 06:00
    const quietHours = { enabled: true, start_minute_of_day: 22 * 60, end_minute_of_day: 6 * 60 };
    expect(isQuietHoursActive(quietHours, 23 * 60)).toBe(true); // 23:00
    expect(isQuietHoursActive(quietHours, 0)).toBe(true); // midnight
    expect(isQuietHoursActive(quietHours, 5 * 60 + 59)).toBe(true); // 05:59
    expect(isQuietHoursActive(quietHours, 6 * 60)).toBe(false); // 06:00, window ends (exclusive)
    expect(isQuietHoursActive(quietHours, 12 * 60)).toBe(false); // noon, well outside
    expect(isQuietHoursActive(quietHours, 21 * 60 + 59)).toBe(false); // 21:59, just before start
  });
});
